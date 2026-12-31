//! The issue operations and the provider on the in-memory services (card X-1): who files, the
//! comment-only rules, the source, the rate limit, templates, mutes, reopen, the copy and purge
//! hooks, the report branch of `getIssue`, paging with a bounded scan, tenant isolation and
//! `listIssueEvents`.

use super::limits::FilingLimits;
use super::store::{IssueStore, NewReport, RevealRequestRow};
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
    mem_nodes: Arc<crate::nodes::memory::MemoryNodeStore>,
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
    let (mut s, handles) = Services::in_memory_with_handles();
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
        mem_nodes: handles.nodes,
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
                    error_reference: None,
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
                report_hold: None,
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
                    error_reference: None,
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

// ----------------------------------------------------------------------------- card X-2 tests

async fn seed_report(
    w: &World,
    app: NodeId,
    token: &str,
    email: Option<&str>,
    hold_until: Option<OffsetDateTime>,
    expires_at: Option<OffsetDateTime>,
    created_at: OffsetDateTime,
) -> (Issue, String, String) {
    let issue = w.report_issue(app).await;
    let visit_id = format!("{:032x}", issue.node.id.0.as_u128());
    let reporter = "p_abcdef012345".to_string();
    w.s.issues
        .store()
        .insert_full_report(
            w.team.id,
            issue.node.id,
            super::store::NewFullReport {
                visit_id: visit_id.clone(),
                reporter: reporter.clone(),
                reporter_member: false,
                reporter_email: email.map(str::to_string),
                reporter_email_delete_at: None,
                choices: json!({
                    "customer": "pseudonymise",
                    "phone": "pseudonymise",
                    "address": "remove",
                }),
                context: json!({ "route": "/checkout", "browser": "Firefox", "screen": "1280x800" }),
                report_title: "Reporter wrote: checkout froze".into(),
                screenshot_node_id: None,
                records: 2,
                raw_records: serde_json::json!([]),
                raw_copy_hold_until: hold_until,
                receipt_token_hash: Some(crate::identity::secret::sha256(token)),
                receipt_expires_at: expires_at,
                revealed: json!({}),
                refused_fields: Vec::new(),
                created_at,
            },
        )
        .await
        .unwrap();
    (issue, visit_id, reporter)
}

fn api_hint(r: Result<impl std::fmt::Debug>) -> Option<String> {
    match r {
        Err(Error::Api(a)) => a.hint,
        other => panic!("expected an API error, got {other:?}"),
    }
}

/// Card X-2: a refused field cannot be asked again (`409 conflict`), while the reporter can
/// later change their mind ("allow after all") while the raw copy still exists.
#[tokio::test]
async fn a_refused_field_cannot_be_asked_again_and_allow_after_all_works() {
    let w = world().await;
    let raw = Arc::new(MemoryRawCopy::new());
    w.s.issues.set_raw_copy(raw.clone());
    let app = w.app().await;
    let token = crate::identity::secret::random_secret(reports::RECEIPT_TOKEN_PREFIX);
    let now = crate::now();
    let (issue, visit_id, reporter) = seed_report(
        &w,
        app,
        &token,
        None,
        Some(now + reports::MAX_RAW_COPY_HOLD),
        Some(now + reports::DEFAULT_RECEIPT_LIFETIME),
        now,
    )
    .await;
    raw.insert(
        w.team.id,
        Some(app),
        &visit_id,
        &reporter,
        "customer",
        RevealedEntry {
            value: json!("kati@example.test"),
            pseudonym: crate::privacy::Pseudonym::parse("p_112233445566").unwrap(),
        },
    );

    // Ask to reveal `customer`.
    let req =
        w.s.issues
            .create_reveal_request(
                &w.s,
                &w.m(),
                issue.node.id,
                CreateRevealRequest {
                    fields: vec!["customer".into()],
                    reason: "Need to find which order failed".into(),
                },
            )
            .await
            .unwrap();
    assert_eq!(req.fields.len(), 1);
    assert_eq!(req.fields[0].state, RevealFieldState::Pending);

    // A removed field cannot be asked for.
    let removed_err =
        w.s.issues
            .create_reveal_request(
                &w.s,
                &w.m(),
                issue.node.id,
                CreateRevealRequest {
                    fields: vec!["address".into()],
                    reason: "Need address".into(),
                },
            )
            .await;
    assert_eq!(code(removed_err), ErrorCode::Conflict);

    // The reporter refuses `customer`.
    let receipt =
        w.s.issues
            .decide_reveal(
                &w.s,
                DecideIssueReveal {
                    token: token.clone(),
                    request_id: Some(req.id),
                    fields: vec![FieldDecision {
                        field: "customer".into(),
                        choice: RevealChoice::Refuse,
                    }],
                },
            )
            .await
            .unwrap();
    assert!(receipt.reveal_requests.is_empty());

    // Nobody can ask again about `customer` (`409 conflict`, hint `field_refused`).
    let again =
        w.s.issues
            .create_reveal_request(
                &w.s,
                &w.m(),
                issue.node.id,
                CreateRevealRequest {
                    fields: vec!["customer".into()],
                    reason: "Asking again".into(),
                },
            )
            .await;
    assert_eq!(api_hint(again).as_deref(), Some(reveal::FIELD_REFUSED_HINT));

    // Other fields can still be asked for.
    let phone_req =
        w.s.issues
            .create_reveal_request(
                &w.s,
                &w.m(),
                issue.node.id,
                CreateRevealRequest {
                    fields: vec!["phone".into()],
                    reason: "To check SMS delivery".into(),
                },
            )
            .await
            .unwrap();
    assert_eq!(phone_req.fields[0].field, "phone");

    // The reporter changes their mind on the receipt ("allow after all").
    let after =
        w.s.issues
            .decide_reveal(
                &w.s,
                DecideIssueReveal {
                    token: token.clone(),
                    request_id: None,
                    fields: vec![FieldDecision {
                        field: "customer".into(),
                        choice: RevealChoice::Allow,
                    }],
                },
            )
            .await
            .unwrap();
    assert!(
        after
            .choices
            .iter()
            .any(|c| c.field == "customer" && c.choice == "include")
    );
    let read = w.s.issues.get(&w.s, &w.m(), issue.node.id).await.unwrap();
    let revealed = &read.report.unwrap().revealed;
    assert_eq!(revealed.len(), 1);
    assert_eq!(revealed[0].field, "customer");
    assert_eq!(revealed[0].values, vec![json!("kati@example.test")]);
}

/// Card X-2: an allowed field is decrypted only into this issue (never copied), agents with
/// `edit` see the pseudonym instead of the raw value, the actor of `issue.reveal_decided` is
/// `{kind: issue_receipt, id: issue_node}`, and no personal value ever appears in a journal event.
#[tokio::test]
async fn allowed_field_is_decrypted_only_into_the_issue_and_never_in_the_event() {
    let w = world().await;
    let raw = Arc::new(MemoryRawCopy::new());
    w.s.issues.set_raw_copy(raw.clone());
    let app = w.app().await;
    let token = crate::identity::secret::random_secret(reports::RECEIPT_TOKEN_PREFIX);
    let now = crate::now();
    let (issue, visit_id, reporter) = seed_report(
        &w,
        app,
        &token,
        None,
        Some(now + reports::MAX_RAW_COPY_HOLD),
        Some(now + reports::DEFAULT_RECEIPT_LIFETIME),
        now,
    )
    .await;
    let secret_email = "secret-reporter-value@example.test";
    let pseudo = crate::privacy::Pseudonym::parse("p_deadbeef1234").unwrap();
    raw.insert(
        w.team.id,
        Some(app),
        &visit_id,
        &reporter,
        "customer",
        RevealedEntry {
            value: json!(secret_email),
            pseudonym: pseudo.clone(),
        },
    );

    let req =
        w.s.issues
            .create_reveal_request(
                &w.s,
                &w.m(),
                issue.node.id,
                CreateRevealRequest {
                    fields: vec!["customer".into()],
                    reason: "Investigating payment failure".into(),
                },
            )
            .await
            .unwrap();

    w.s.issues
        .decide_reveal(
            &w.s,
            DecideIssueReveal {
                token: token.clone(),
                request_id: Some(req.id),
                fields: vec![FieldDecision {
                    field: "customer".into(),
                    choice: RevealChoice::Allow,
                }],
            },
        )
        .await
        .unwrap();

    // Person with `edit` sees the decrypted value.
    let by_person = w.s.issues.get(&w.s, &w.m(), issue.node.id).await.unwrap();
    let r = by_person.report.expect("member with edit sees report");
    assert_eq!(r.revealed.len(), 1);
    assert_eq!(r.revealed[0].field, "customer");
    assert_eq!(r.revealed[0].values, vec![json!(secret_email)]);

    // Person with `view` sees no report at all.
    let by_viewer = w.s.issues.get(&w.s, &w.v(), issue.node.id).await.unwrap();
    assert!(by_viewer.report.is_none());

    // Agent with `edit` sees the pseudonym, NEVER the decrypted raw value.
    let agent = w.agent(w.member, Role::Edit).await;
    let by_agent = w.s.issues.get(&w.s, &agent, issue.node.id).await.unwrap();
    let ar = by_agent.report.expect("agent with edit sees report");
    let agent_json = serde_json::to_string(&ar).unwrap();
    assert!(
        !agent_json.contains(secret_email),
        "agent must never see raw value: {agent_json}"
    );
    assert_eq!(ar.revealed.len(), 1);
    assert_eq!(
        ar.revealed[0].values,
        vec![serde_json::to_value(&pseudo).unwrap()]
    );

    // Also via `listIssues`, an agent sees only the pseudonym.
    let listed =
        w.s.issues
            .list(&w.s, &agent, ListIssues::default())
            .await
            .unwrap();
    let listed_json = serde_json::to_string(&listed).unwrap();
    assert!(
        !listed_json.contains(secret_email),
        "listIssues must not leak raw value to agent: {listed_json}"
    );

    // Copying the issue does NOT copy the report or revealed values (review R12).
    let copy =
        w.s.nodes
            .copy(
                &w.m(),
                issue.node.id,
                CopyRequest {
                    parent_id: w.folder,
                    name: Some("copied report".into()),
                    on_conflict: OnConflict::Rename,
                },
            )
            .await
            .unwrap()
            .value;
    w.deliver().await;
    let copied_issue = w.s.issues.get(&w.s, &w.m(), copy.id).await.unwrap();
    assert!(copied_issue.report.is_none());

    // Journal entries: `issue.reveal_decided` has actor `issue_receipt` (id = issue node,
    // on_behalf_of = null) and NEVER carries any value.
    let entries = w.s.journal.read(&w.o(), None, 1000).await.unwrap().items;
    let decided = entries
        .iter()
        .find(|e| {
            e.node_id == Some(issue.node.id)
                && e.event == crate::journal::EventType::IssueRevealDecided
        })
        .expect("issue.reveal_decided entry");
    assert_eq!(decided.actor.actor.kind, PrincipalKind::IssueReceipt);
    assert_eq!(decided.actor.actor.id.0, issue.node.id.0);
    assert_eq!(decided.actor.on_behalf_of, None);
    assert_eq!(decided.data["request_id"], json!(req.id));
    assert_eq!(decided.data["allowed"], json!(["customer"]));
    assert_eq!(decided.data["refused"], json!([]));
    for e in &entries {
        let txt = serde_json::to_string(e).unwrap();
        assert!(
            !txt.contains(secret_email),
            "journal must never contain revealed value: {txt}"
        );
        assert!(
            !txt.contains(&token),
            "journal must never contain plaintext receipt token"
        );
    }

    // Changes feed: `issue.reveal_requested` and `issue.reveal_decided` are hidden from `view`.
    let viewer_ctx = w.v();
    let access = crate::journal::feed::ServicesAccess {
        services: &w.s,
        ctx: &viewer_ctx,
    };
    let viewer_feed = crate::journal::feed::list_changes(
        &*w.s.journal,
        &access,
        &viewer_ctx,
        crate::journal::feed::ChangesQuery {
            after: None,
            limit: Some(100),
            wait: std::time::Duration::ZERO,
            node: None,
        },
    )
    .await
    .unwrap();
    assert!(!viewer_feed.items.iter().any(|e| matches!(
        e.event,
        crate::journal::EventType::IssueRevealRequested
            | crate::journal::EventType::IssueRevealDecided
    )));
}

/// Card X-2: `resolveIssueReceipt` never leaks edits made by others to `issue.content.title`;
/// unknown and expired tokens return `404` with no plaintext token stored or logged.
#[tokio::test]
async fn receipt_hides_edits_by_others_and_stores_only_hashes() {
    let w = world().await;
    let app = w.app().await;
    let token = crate::identity::secret::random_secret(reports::RECEIPT_TOKEN_PREFIX);
    let expired_token = crate::identity::secret::random_secret(reports::RECEIPT_TOKEN_PREFIX);
    let now = crate::now();
    let (issue, _, _) = seed_report(
        &w,
        app,
        &token,
        None,
        Some(now + reports::MAX_RAW_COPY_HOLD),
        Some(now + reports::DEFAULT_RECEIPT_LIFETIME),
        now,
    )
    .await;
    let _expired_issue = seed_report(
        &w,
        app,
        &expired_token,
        None,
        None,
        Some(now - time::Duration::seconds(1)),
        now - time::Duration::days(100),
    )
    .await;

    // A team member edits the issue's title to internal/sensitive text.
    w.update(
        &w.m(),
        issue.node.id,
        json!({ "title": "INTERNAL: enterprise customer XYZ churn risk" }),
    )
    .await
    .unwrap();

    let receipt = w.s.issues.resolve_receipt(&token).await.unwrap();
    assert_eq!(receipt.issue_title, "Reporter wrote: checkout froze");
    assert!(!receipt.issue_title.contains("INTERNAL"));
    assert_eq!(receipt.status, IssueStatus::Open);

    // Stored report holds ONLY the SHA-256 hash, never plaintext.
    let stored =
        w.s.issues
            .store()
            .report_full(w.team.id, issue.node.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        stored.receipt_token_hash,
        Some(crate::identity::secret::sha256(&token))
    );
    let debug_req = format!(
        "{:?}",
        ResolveReceipt {
            token: token.clone()
        }
    );
    assert!(!debug_req.contains(&token));

    // Unknown and expired tokens both return `404` with comparable timing.
    let unknown_tok = "ruum_rcpt_unknown_token_0000000000000000000000";
    assert_eq!(
        code(w.s.issues.resolve_receipt(unknown_tok).await),
        ErrorCode::NotFound
    );
    assert_eq!(
        code(w.s.issues.resolve_receipt(&expired_token).await),
        ErrorCode::NotFound
    );

    let rounds = 40;
    let t_unk = std::time::Instant::now();
    for _ in 0..rounds {
        let _ = w.s.issues.resolve_receipt(unknown_tok).await;
    }
    let d_unk = t_unk.elapsed().as_nanos().max(1);
    let t_exp = std::time::Instant::now();
    for _ in 0..rounds {
        let _ = w.s.issues.resolve_receipt(&expired_token).await;
    }
    let d_exp = t_exp.elapsed().as_nanos().max(1);
    // Crude check: neither path is orders of magnitude slower than the other.
    let ratio = d_unk.max(d_exp) / d_unk.min(d_exp);
    assert!(
        ratio < 20,
        "timing ratio too large: unk={d_unk}ns exp={d_exp}ns"
    );
}

/// Card X-2: the hold ends at close (releasing in O-3b and scheduling `reporter_email` deletion
/// for close + 30 days) or after 30 days; reopening within 30 days clears the deletion time and
/// restores the hold, while reopening after 30 days does neither.
#[tokio::test]
async fn hold_ends_at_close_or_30_days_and_reporter_email_sweeps_after_30_days() {
    let w = world().await;
    let raw = Arc::new(MemoryRawCopy::new());
    w.s.issues.set_raw_copy(raw.clone());
    let app = w.app().await;
    let token = crate::identity::secret::random_secret(reports::RECEIPT_TOKEN_PREFIX);
    let now = crate::now();
    let (issue, visit_id, _) = seed_report(
        &w,
        app,
        &token,
        Some("reporter@example.test"),
        Some(now + reports::MAX_RAW_COPY_HOLD),
        Some(now + reports::DEFAULT_RECEIPT_LIFETIME),
        now,
    )
    .await;
    let row =
        w.s.issues
            .store()
            .report_full(w.team.id, issue.node.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(row.visit_id, visit_id);
    let located = reports::report_raw_copy(w.team.id, Some(app), &row).unwrap();
    reports::RawCopy::hold(
        raw.as_ref(),
        &located,
        Some(now + reports::MAX_RAW_COPY_HOLD),
    )
    .await
    .unwrap();

    // Closing releases the hold and schedules `reporter_email` deletion for close + 30 days.
    w.update(&w.m(), issue.node.id, json!({ "status": "closed" }))
        .await
        .unwrap();
    assert_eq!(raw.released_count(w.team.id, issue.node.id), 1);
    assert!(raw.hold_until(w.team.id, issue.node.id).is_none());
    let after_close =
        w.s.issues
            .store()
            .report_full(w.team.id, issue.node.id)
            .await
            .unwrap()
            .unwrap();
    assert!(after_close.raw_copy_hold_until.is_none());
    assert!(after_close.reporter_email.is_some());
    let delete_at = after_close
        .reporter_email_delete_at
        .expect("close sets reporter_email_delete_at");
    assert!(delete_at >= now + time::Duration::days(29));
    assert!(delete_at <= now + time::Duration::days(31));

    // Asking for a reveal after close fails with `409 conflict`, hint `raw_copy_gone`.
    let err =
        w.s.issues
            .create_reveal_request(
                &w.s,
                &w.m(),
                issue.node.id,
                CreateRevealRequest {
                    fields: vec!["customer".into()],
                    reason: "Too late".into(),
                },
            )
            .await;
    assert_eq!(api_hint(err).as_deref(), Some(reports::RAW_COPY_GONE_HINT));

    // Reopening within 30 days of report creation clears `reporter_email_delete_at` and restores
    // the hold up to `created_at + 30 days`.
    w.update(&w.m(), issue.node.id, json!({ "status": "open" }))
        .await
        .unwrap();
    let reopened =
        w.s.issues
            .store()
            .report_full(w.team.id, issue.node.id)
            .await
            .unwrap()
            .unwrap();
    assert!(reopened.reporter_email_delete_at.is_none());
    assert!(reopened.raw_copy_hold_until.is_some());
    assert!(
        reopened.raw_copy_hold_until.unwrap() <= reopened.created_at + reports::MAX_RAW_COPY_HOLD
    );

    // The reporter shares a value while the issue is open.
    let reveal = reports::StoredReveal {
        values: vec![json!("kati@example.test")],
        pseudonyms: vec![],
        allow_agents: false,
    };
    w.s.issues
        .store()
        .apply_reveal_decision(super::store::RevealDecisionWrite {
            tenant: w.team.id,
            issue_node_id: issue.node.id,
            request_id: None,
            allowed: vec!["customer".into()],
            refused: vec![],
            revealed_entries: [("customer".to_string(), reveal)].into(),
            now,
            expected_decision_gen: reopened.decision_gen,
        })
        .await
        .unwrap();
    let open =
        w.s.issues
            .sweep_reports(&w.s, now + time::Duration::days(400))
            .await
            .unwrap();
    assert_eq!(open.values_deleted, 0, "an open issue keeps the values");

    // Close again, then sweep before 30 days (keeps email and values) and after 30 days (deletes
    // both).
    w.update(&w.m(), issue.node.id, json!({ "status": "closed" }))
        .await
        .unwrap();
    let s1 =
        w.s.issues
            .sweep_reports(&w.s, now + time::Duration::days(29))
            .await
            .unwrap();
    assert_eq!((s1.emails_deleted, s1.values_deleted), (0, 0));
    let still_there =
        w.s.issues
            .store()
            .report_full(w.team.id, issue.node.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        still_there.reporter_email.as_deref(),
        Some("reporter@example.test")
    );
    assert!(
        still_there
            .revealed
            .to_string()
            .contains("kati@example.test")
    );

    let s2 =
        w.s.issues
            .sweep_reports(&w.s, now + time::Duration::days(31))
            .await
            .unwrap();
    assert_eq!((s2.emails_deleted, s2.values_deleted), (1, 1));
    let gone =
        w.s.issues
            .store()
            .report_full(w.team.id, issue.node.id)
            .await
            .unwrap()
            .unwrap();
    assert!(gone.reporter_email.is_none());
    assert!(gone.reporter_email_delete_at.is_none());
    assert_eq!(gone.revealed, json!({}));

    // An open report's hold also ends after 30 days via sweep.
    let token2 = crate::identity::secret::random_secret(reports::RECEIPT_TOKEN_PREFIX);
    let (open_issue, _, _) = seed_report(
        &w,
        app,
        &token2,
        None,
        Some(now + reports::MAX_RAW_COPY_HOLD),
        Some(now + reports::DEFAULT_RECEIPT_LIFETIME),
        now,
    )
    .await;
    let s3 =
        w.s.issues
            .sweep_reports(&w.s, now + time::Duration::days(31))
            .await
            .unwrap();
    assert_eq!(s3.holds_expired, 1);
    // O-3b ends the hold at its own `until` (at most 30 days after the report), so the sweep
    // releases nothing; it clears the shown end of the hold.
    assert_eq!(raw.released_count(w.team.id, open_issue.node.id), 0);
    let swept =
        w.s.issues
            .store()
            .report_full(w.team.id, open_issue.node.id)
            .await
            .unwrap()
            .unwrap();
    assert!(swept.raw_copy_hold_until.is_none());

    // An issue older than 30 days that is reopened does NOT restore a hold or clear delete_at.
    let old_created = now - time::Duration::days(35);
    let token3 = crate::identity::secret::random_secret(reports::RECEIPT_TOKEN_PREFIX);
    let (old_issue, _, _) = seed_report(
        &w,
        app,
        &token3,
        Some("old@example.test"),
        None,
        Some(now + time::Duration::days(30)),
        old_created,
    )
    .await;
    w.update(&w.m(), old_issue.node.id, json!({ "status": "closed" }))
        .await
        .unwrap();
    w.update(&w.m(), old_issue.node.id, json!({ "status": "open" }))
        .await
        .unwrap();
    let old_after =
        w.s.issues
            .store()
            .report_full(w.team.id, old_issue.node.id)
            .await
            .unwrap()
            .unwrap();
    assert!(old_after.raw_copy_hold_until.is_none());
    assert!(old_after.reporter_email_delete_at.is_some());
}

async fn full_report(w: &World, issue: NodeId) -> super::store::FullReportRow {
    w.s.issues
        .store()
        .report_full(w.team.id, issue)
        .await
        .unwrap()
        .unwrap()
}

/// Backlog T-200 (Kimi finding 1 on X-2): a reopen when the raw copy is gone keeps the reporter
/// e-mail's deletion date, so the sweep still deletes the address while the issue stays open.
#[tokio::test]
async fn a_reopen_without_a_raw_copy_keeps_the_email_deletion_date() {
    let w = world().await;
    let raw = Arc::new(MemoryRawCopy::new());
    w.s.issues.set_raw_copy(raw.clone());
    let app = w.app().await;
    let token = crate::identity::secret::random_secret(reports::RECEIPT_TOKEN_PREFIX);
    let now = crate::now();
    let (issue, visit_id, reporter) = seed_report(
        &w,
        app,
        &token,
        Some("t200@example.test"),
        Some(now + reports::MAX_RAW_COPY_HOLD),
        Some(now + reports::DEFAULT_RECEIPT_LIFETIME),
        now,
    )
    .await;
    w.update(&w.m(), issue.node.id, json!({ "status": "closed" }))
        .await
        .unwrap();
    let delete_at = full_report(&w, issue.node.id)
        .await
        .reporter_email_delete_at
        .expect("close sets the date");
    // The base retention passed after the close: the raw copy is gone.
    raw.expire_raw_copy(w.team.id, &visit_id, &reporter);
    w.update(&w.m(), issue.node.id, json!({ "status": "open" }))
        .await
        .unwrap();
    let reopened = full_report(&w, issue.node.id).await;
    assert_eq!(reopened.reporter_email_delete_at, Some(delete_at));
    assert!(reopened.raw_copy_hold_until.is_none());
    let swept =
        w.s.issues
            .sweep_reports(&w.s, delete_at + time::Duration::minutes(1))
            .await
            .unwrap();
    assert_eq!(swept.emails_deleted, 1);
    assert!(
        full_report(&w, issue.node.id)
            .await
            .reporter_email
            .is_none()
    );
}

/// The raw copy of [`a_reopen_whose_raw_copy_goes_after_the_commit_gets_a_date_again`]: there
/// at the reopen's check, gone at the hold sync after the commit.
struct GoesAfterCheck {
    inner: MemoryRawCopy,
    checks: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl reports::RawCopy for GoesAfterCheck {
    async fn hold(
        &self,
        r: &reports::ReportRawCopy,
        until: Option<OffsetDateTime>,
    ) -> crate::Result<()> {
        self.inner.hold(r, until).await
    }
    async fn exists(&self, _r: &reports::ReportRawCopy) -> crate::Result<bool> {
        Ok(self
            .checks
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            == 0)
    }
    async fn reveal(
        &self,
        r: &reports::ReportRawCopy,
        fields: &[String],
    ) -> crate::Result<std::collections::BTreeMap<String, Vec<reports::RevealedEntry>>> {
        self.inner.reveal(r, fields).await
    }
}

/// Backlog T-200: the expiry race. The reopen's check finds the raw copy, so the reopen clears
/// the e-mail's deletion date; the hold sync after the commit finds it gone and gives the e-mail
/// a date again (30 days from then), so the address never stays for ever.
#[tokio::test]
async fn a_reopen_whose_raw_copy_goes_after_the_commit_gets_a_date_again() {
    let w = world().await;
    let app = w.app().await;
    let token = crate::identity::secret::random_secret(reports::RECEIPT_TOKEN_PREFIX);
    let now = crate::now();
    let (issue, _, _) = seed_report(
        &w,
        app,
        &token,
        Some("t200-race@example.test"),
        Some(now + reports::MAX_RAW_COPY_HOLD),
        Some(now + reports::DEFAULT_RECEIPT_LIFETIME),
        now,
    )
    .await;
    w.update(&w.m(), issue.node.id, json!({ "status": "closed" }))
        .await
        .unwrap();
    w.s.issues.set_raw_copy(Arc::new(GoesAfterCheck {
        inner: MemoryRawCopy::new(),
        checks: Default::default(),
    }));
    let before = crate::now();
    w.update(&w.m(), issue.node.id, json!({ "status": "open" }))
        .await
        .unwrap();
    let row =
        w.s.issues
            .store()
            .report_full(w.team.id, issue.node.id)
            .await
            .unwrap()
            .unwrap();
    assert!(
        row.raw_copy_hold_until.is_none(),
        "the gone hold is not shown"
    );
    let date = row
        .reporter_email_delete_at
        .expect("the race must not lose the deletion date");
    assert!(date >= before + reports::REPORTER_EMAIL_RETENTION);
    assert!(date <= crate::now() + reports::REPORTER_EMAIL_RETENTION);
}

/// Kimi's review 2 of CONSENT-1: the encrypted copies are in the log records, and a smaller plan
/// keeps those for a shorter time. The sweep shortens the hold and its shown end with it, and
/// ends a hold whose records are gone.
#[tokio::test]
async fn a_hold_follows_a_smaller_plan() {
    use crate::telemetry::retention::holds_for;
    use crate::tenants::Plan;
    let w = world().await;
    let app = w.app().await;
    let raw = Arc::new(MemoryRawCopy::new());
    w.s.issues.set_raw_copy(raw.clone());
    let now = crate::now();
    let mut issues = vec![];
    for created in [now, now - time::Duration::days(10)] {
        let token = crate::identity::secret::random_secret(reports::RECEIPT_TOKEN_PREFIX);
        let (issue, _, _) = seed_report(
            &w,
            app,
            &token,
            None,
            Some(created + holds_for(Plan::Team)),
            Some(now + reports::DEFAULT_RECEIPT_LIFETIME),
            created,
        )
        .await;
        issues.push(issue.node.id);
    }
    let shown = async |id| {
        let row = w.s.issues.store().report_full(w.team.id, id).await;
        row.unwrap().unwrap().raw_copy_hold_until
    };
    w.s.issues.sweep_reports(&w.s, now).await.unwrap();
    assert_eq!(shown(issues[0]).await, Some(now + holds_for(Plan::Team)));
    let hold = w.s.tenants.hold_limits(w.team.id).await.unwrap();
    let entry = crate::audit::NewAuditEntry::new("platform.plan_changed");
    w.s.tenants
        .set_plan_audited(&w.m(), hold, Plan::Free, None, entry)
        .await
        .unwrap();
    w.s.issues.sweep_reports(&w.s, now).await.unwrap();
    let kept = Some(now + holds_for(Plan::Free));
    assert_eq!(shown(issues[0]).await, kept);
    assert_eq!(raw.hold_until(w.team.id, issues[0]), kept);
    assert_eq!(shown(issues[1]).await, None, "its records are gone");
    assert_eq!(raw.hold_until(w.team.id, issues[1]), None);
}

/// CONSENT-1 next to PRIV-2 (integration of run 45): the copies are in the log records, which go by
/// the plan. So a new report holds and shows its copies no longer than that, with a removed field
/// (no hold, the app's own retention) and without one.
#[tokio::test]
async fn a_new_report_shows_its_copies_no_longer_than_the_plan_keeps_them() {
    use crate::telemetry::retention::holds_for;
    use crate::tenants::Plan;
    let w = world().await;
    let raw = Arc::new(MemoryRawCopy::new());
    w.s.issues.set_raw_copy(raw.clone());
    let app = w.app().await;
    let store = w.s.apps.store();
    let row = store.get_app(w.team.id, app).await.unwrap().unwrap();
    let mut settings = row.settings.clone();
    settings.raw_copy_days = 7;
    store
        .update_settings(&w.o(), app, &row.settings, &settings, json!({}))
        .await
        .unwrap()
        .unwrap();
    let hold = w.s.tenants.hold_limits(w.team.id).await.unwrap();
    let entry = crate::audit::NewAuditEntry::new("platform.plan_changed");
    w.s.tenants
        .set_plan_audited(&w.m(), hold, Plan::Free, None, entry)
        .await
        .unwrap();
    for removes in [false, true] {
        let visit = Uuid::now_v7().simple().to_string();
        let mut report = t231_report(&w, &visit, "abcdefghijklmnopqrstuv");
        report.reporter_member = true;
        if removes {
            report.choices.insert("phone".into(), FieldChoice::Remove);
        }
        let filed =
            w.s.issues
                .file_report(&w.s, w.team.id, app, report)
                .await
                .unwrap();
        let issue = filed.issue.value.node.id;
        let row = w.s.issues.store().report_full(w.team.id, issue).await;
        let row = row.unwrap().unwrap();
        let shown = row.raw_copy_hold_until.expect("the copy is there");
        // The row's own time is a moment after the hold's.
        assert!(
            shown <= row.created_at + holds_for(Plan::Free),
            "removes {removes}: {}",
            shown - row.created_at
        );
        let held = raw.hold_until(w.team.id, issue);
        assert_eq!(held, (!removes).then_some(shown), "removes {removes}");
    }
}

/// Backlog T-200 (Kimi finding 2 on X-2): `Debug` of report rows, revealed values, decisions and
/// the reveal mail never prints an e-mail address or a revealed value (`tracing`'s `?value`,
/// assertion messages).
#[test]
fn debug_of_report_types_never_prints_an_address_or_a_value() {
    use crate::privacy::Pseudonym;
    use reports::{RevealedEntry, StoredReveal};
    let email = "t200-debug@example.test";
    let value = "Alice T200 Secretvalue";
    let entry = RevealedEntry {
        value: json!(value),
        pseudonym: Pseudonym::parse("p_123456789abc").unwrap(),
    };
    let stored = StoredReveal::from_entries(vec![entry.clone()], false);
    let revealed = json!({ "customer": serde_json::to_value(&stored).unwrap() });
    let now = crate::now();
    let new_row = super::store::NewFullReport {
        visit_id: "0123456789abcdef0123456789abcdef".into(),
        reporter: "p_abcdef012345".into(),
        reporter_member: false,
        reporter_email: Some(email.into()),
        reporter_email_delete_at: None,
        choices: json!({ "customer": "include" }),
        context: json!({}),
        report_title: "t".into(),
        screenshot_node_id: None,
        records: 1,
        raw_records: json!([]),
        raw_copy_hold_until: None,
        receipt_token_hash: Some([7; 32]),
        receipt_expires_at: None,
        revealed: revealed.clone(),
        refused_fields: Vec::new(),
        created_at: now,
    };
    let full = super::store::FullReportRow {
        tenant_id: TenantId::new(),
        issue_node_id: NodeId::new(),
        visit_id: new_row.visit_id.clone(),
        reporter: new_row.reporter.clone(),
        reporter_member: false,
        reporter_email: Some(email.into()),
        reporter_email_delete_at: None,
        choices: json!({}),
        context: json!({}),
        report_title: "t".into(),
        screenshot_node_id: None,
        records: 1,
        raw_records: json!([]),
        raw_copy_hold_until: None,
        receipt_token_hash: Some([7; 32]),
        receipt_expires_at: None,
        revealed: revealed.clone(),
        refused_fields: Vec::new(),
        created_at: now,
        raw_hold_gen: 0,
        decision_gen: 0,
    };
    let decision = super::store::RevealDecisionWrite {
        tenant: full.tenant_id,
        issue_node_id: full.issue_node_id,
        request_id: None,
        allowed: vec!["customer".into()],
        refused: Vec::new(),
        revealed_entries: [("customer".to_string(), stored.clone())].into(),
        now,
        expected_decision_gen: 0,
    };
    let fields = vec!["customer".to_string()];
    let mail = crate::tenants::mail::RevealRequestMail {
        to: email,
        app_name: "Shop",
        fields: &fields,
        reason: "why",
    };
    let rendered = crate::tenants::mail::reveal_request_mail(&mail);
    let field = RevealedField {
        field: "customer".into(),
        values: vec![json!(value)],
    };
    let texts = [
        format!("{entry:?}"),
        format!("{stored:?}"),
        format!("{new_row:?}"),
        format!("{full:?}"),
        format!("{:?}", full.as_view()),
        format!("{decision:?}"),
        format!("{mail:?}"),
        format!("{rendered:?}"),
        format!("{field:?}"),
        format!("{full:#?}"),
    ];
    for t in &texts {
        assert!(!t.contains(email), "an address in {t}");
        assert!(!t.contains("Secretvalue"), "a value in {t}");
    }
    // The rows still say what they hold.
    assert!(texts[3].contains("[redacted]") && texts[3].contains("p_abcdef012345"));
}

/// Card X-2: `createIssueRevealRequest` is users only and emails the reporter (naming the app
/// and the reason as untrusted text, with no values and no token) when they left an email.
#[tokio::test]
async fn reveal_request_is_users_only_and_emails_reporter_safely() {
    let w = world().await;
    // The raw copy of the report exists (memory border; the seed has no O-3b records).
    w.s.issues.set_raw_copy(Arc::new(MemoryRawCopy::new()));
    let mailer = Arc::new(crate::tenants::mail::MemoryMailer::default());
    w.s.issues.set_mailer(mailer.clone());
    let app = w.app().await;
    let token = crate::identity::secret::random_secret(reports::RECEIPT_TOKEN_PREFIX);
    let now = crate::now();
    let (issue, _, _) = seed_report(
        &w,
        app,
        &token,
        Some("reporter@example.test"),
        Some(now + reports::MAX_RAW_COPY_HOLD),
        Some(now + reports::DEFAULT_RECEIPT_LIFETIME),
        now,
    )
    .await;

    // An agent (even with manage scope) gets `403 user_required`.
    let agent = w.agent(w.member, Role::Manage).await;
    let agent_err =
        w.s.issues
            .create_reveal_request(
                &w.s,
                &agent,
                issue.node.id,
                CreateRevealRequest {
                    fields: vec!["customer".into()],
                    reason: "Agent asking".into(),
                },
            )
            .await;
    assert_eq!(code(agent_err), ErrorCode::UserRequired);
    assert!(mailer.sent().is_empty());

    // A user with `edit` succeeds and sends the email.
    let reason = "Need to check <script>alert(1)</script> order #42";
    w.s.issues
        .create_reveal_request(
            &w.s,
            &w.m(),
            issue.node.id,
            CreateRevealRequest {
                fields: vec!["customer".into()],
                reason: reason.into(),
            },
        )
        .await
        .unwrap();

    let sent = mailer.sent();
    assert_eq!(sent.len(), 1);
    let mail = &sent[0];
    assert_eq!(mail.to, "reporter@example.test");
    assert!(mail.body.contains("planner-"));
    assert!(mail.body.contains("untrusted text"));
    assert!(mail.body.contains("order #42"));
    assert!(!mail.body.contains(&token));
    let html = mail.html.as_deref().unwrap();
    assert!(!html.contains("<script>"));
    assert!(html.contains("&lt;script&gt;"));
    assert!(!html.contains(&token));
}

/// Card X-2: `file_report` (internal API for G-4) mints a >=128-bit receipt token, stores only
/// its hash, places a hold, and decrypts initially-included fields into the issue only.
#[tokio::test]
async fn file_report_mints_token_holds_raw_copy_and_decrypts_included_fields() {
    let w = world().await;
    let raw = Arc::new(MemoryRawCopy::new());
    w.s.issues.set_raw_copy(raw.clone());
    let app = w.app().await;
    let visit_id = "abcdef0123456789abcdef0123456789".to_string();
    // The 22 characters of a pairwise subject (`pairwise:<reporter>`).
    let reporter = "Reporter_999999-abcdef".to_string();
    raw.insert(
        w.team.id,
        Some(app),
        &visit_id,
        &reporter,
        "customer",
        RevealedEntry {
            value: json!("included-at-report@example.test"),
            pseudonym: crate::privacy::Pseudonym::parse("p_aabbccddeeff").unwrap(),
        },
    );
    let mut fields = Map::new();
    fields.insert("steps".into(), json!("Click buy"));
    fields.insert("actual".into(), json!("Error 500"));
    let mut choices = std::collections::BTreeMap::new();
    choices.insert("customer".into(), FieldChoice::Include);
    choices.insert("phone".into(), FieldChoice::Pseudonymise);

    let filed =
        w.s.issues
            .file_report(
                &w.s,
                w.team.id,
                app,
                FileReport {
                    parent_id: w.folder,
                    template_id: "gallery:issue-bug".into(),
                    title: "Checkout failed".into(),
                    fields,
                    body: String::new(),
                    fingerprint: None,
                    deployment_id: None,
                    visit_id: visit_id.clone(),
                    reporter: reporter.clone(),
                    reporter_member: false,
                    reporter_email: Some("buyer@example.test".into()),
                    choices,
                    context: json!({ "route": "/buy" }),
                    screenshot_node_id: None,
                    records: 1,
                    raw_records: vec![crate::telemetry::raw_copy::RecordId {
                        id: uuid::Uuid::now_v7(),
                        time: crate::now(),
                        trace_id: None,
                        available_fields: vec!["customer".into(), "phone".into()],
                    }],
                    hold_raw_copy: true,
                    error_reference: None,
                },
            )
            .await
            .unwrap();

    let token = filed.receipt_token.as_ref().expect("non-member gets token");
    assert!(token.starts_with(reports::RECEIPT_TOKEN_PREFIX));
    // 256 random bits base64url (43 chars) + prefix >= 53 chars (well over 128 bits).
    assert!(token.len() >= 53);
    assert!(
        raw.hold_until(w.team.id, filed.issue.value.node.id)
            .is_some()
    );

    let receipt = w.s.issues.resolve_receipt(token).await.unwrap();
    assert_eq!(receipt.issue_title, "Checkout failed");
    assert!(receipt.raw_copy_until.is_some());

    let read =
        w.s.issues
            .get(&w.s, &w.m(), filed.issue.value.node.id)
            .await
            .unwrap();
    let rep = read.report.unwrap();
    assert_eq!(rep.revealed.len(), 1);
    assert_eq!(
        rep.revealed[0].values,
        vec![json!("included-at-report@example.test")]
    );
}

/// Card X-2: tenant isolation — a receipt token of tenant A never reaches tenant B's report.
#[tokio::test]
async fn receipt_tokens_are_isolated_across_tenants() {
    let w = world().await;
    // The raw copy of the reports exists (memory border; the seeds have no O-3b records).
    w.s.issues.set_raw_copy(Arc::new(MemoryRawCopy::new()));
    let app_a = w.app().await;
    let tok_a = crate::identity::secret::random_secret(reports::RECEIPT_TOKEN_PREFIX);
    let now = crate::now();
    let (issue_a, _, _) = seed_report(
        &w,
        app_a,
        &tok_a,
        None,
        Some(now + reports::MAX_RAW_COPY_HOLD),
        Some(now + reports::DEFAULT_RECEIPT_LIFETIME),
        now,
    )
    .await;

    // Create a second tenant B in the same Services.
    let owner_b =
        w.s.identity
            .upsert_from_login(&login("owner-b"))
            .await
            .unwrap();
    let team_b =
        w.s.tenants
            .create_team(&Actor::user(owner_b.id), "Other Club".into())
            .await
            .unwrap();
    let ob = ctx(team_b.id, owner_b.id);
    let folder_b =
        w.s.nodes
            .create(
                &ob,
                NewNode {
                    parent_id: team_b.root_node_id,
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
    let app_b =
        w.s.apps
            .create(
                &ob,
                crate::apps::CreateApp {
                    reuse_retired_address: false,
                    parent_id: folder_b,
                    name: format!("bravo-{}", &Uuid::now_v7().simple().to_string()[24..]),
                    settings: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id;
    let mut fields_b = Map::new();
    fields_b.insert("steps".into(), json!("open"));
    fields_b.insert("actual".into(), json!("oops"));
    let issue_b =
        w.s.issues
            .file_platform_issue(
                &w.s,
                team_b.id,
                app_b,
                PlatformIssue {
                    parent_id: folder_b,
                    source: IssueSource::Report,
                    template_id: "gallery:issue-bug".into(),
                    title: "Bravo secret bug".into(),
                    fields: fields_b,
                    body: String::new(),
                    fingerprint: None,
                    parent_issue_id: None,
                    deployment_id: None,
                    error_reference: None,
                },
            )
            .await
            .unwrap()
            .value;
    let tok_b = crate::identity::secret::random_secret(reports::RECEIPT_TOKEN_PREFIX);
    w.s.issues
        .store()
        .insert_full_report(
            team_b.id,
            issue_b.node.id,
            super::store::NewFullReport {
                visit_id: format!("{:032x}", issue_b.node.id.0.as_u128()),
                reporter: "p_bravo000001".into(),
                reporter_member: false,
                reporter_email: None,
                reporter_email_delete_at: None,
                choices: json!({ "customer": "pseudonymise" }),
                context: json!({}),
                report_title: "Bravo reporter title".into(),
                screenshot_node_id: None,
                records: 1,
                raw_records: serde_json::json!([]),
                raw_copy_hold_until: Some(now + reports::MAX_RAW_COPY_HOLD),
                receipt_token_hash: Some(crate::identity::secret::sha256(&tok_b)),
                receipt_expires_at: Some(now + reports::DEFAULT_RECEIPT_LIFETIME),
                revealed: json!({}),
                refused_fields: Vec::new(),
                created_at: now,
            },
        )
        .await
        .unwrap();

    // Token A resolves only A's report and never touches B.
    let ra = w.s.issues.resolve_receipt(&tok_a).await.unwrap();
    assert_eq!(ra.issue_title, "Reporter wrote: checkout froze");
    let rb = w.s.issues.resolve_receipt(&tok_b).await.unwrap();
    assert_eq!(rb.issue_title, "Bravo reporter title");

    // Tenant B's owner cannot ask for a reveal on A's issue (`404`).
    let cross =
        w.s.issues
            .create_reveal_request(
                &w.s,
                &ob,
                issue_a.node.id,
                CreateRevealRequest {
                    fields: vec!["customer".into()],
                    reason: "Cross tenant attempt".into(),
                },
            )
            .await;
    assert_eq!(code(cross), ErrorCode::NotFound);

    // Tenant A's token deciding cannot answer a reveal request belonging to tenant B.
    let req_b =
        w.s.issues
            .create_reveal_request(
                &w.s,
                &ob,
                issue_b.node.id,
                CreateRevealRequest {
                    fields: vec!["customer".into()],
                    reason: "Legit B request".into(),
                },
            )
            .await
            .unwrap();
    let cross_decide =
        w.s.issues
            .decide_reveal(
                &w.s,
                DecideIssueReveal {
                    token: tok_a.clone(),
                    request_id: Some(req_b.id),
                    fields: vec![FieldDecision {
                        field: "customer".into(),
                        choice: RevealChoice::Refuse,
                    }],
                },
            )
            .await;
    assert_eq!(code(cross_decide), ErrorCode::NotFound);
    // B's reveal request is still open and untouched.
    let rb_after = w.s.issues.resolve_receipt(&tok_b).await.unwrap();
    assert_eq!(rb_after.reveal_requests.len(), 1);
    assert_eq!(rb_after.reveal_requests[0].id, req_b.id);
}

/// Card X-2 (Kimi reviews): the O-3b hold follows the issue's status. A sync after the status
/// write that fails is corrected by the next report sweep, which syncs every report of the last
/// 30 days; a stale call (an older hold generation) changes nothing.
#[tokio::test]
async fn the_hold_follows_the_status_and_the_sweep_corrects_it() {
    let w = world().await;
    let raw = Arc::new(MemoryRawCopy::new());
    w.s.issues.set_raw_copy(raw.clone());
    let app = w.app().await;
    let token = crate::identity::secret::random_secret(reports::RECEIPT_TOKEN_PREFIX);
    let now = crate::now();
    let (issue, _, _) = seed_report(
        &w,
        app,
        &token,
        None,
        Some(now + reports::MAX_RAW_COPY_HOLD),
        Some(now + reports::DEFAULT_RECEIPT_LIFETIME),
        now,
    )
    .await;
    let (t, i) = (w.team.id, issue.node.id);
    let report = || {
        let store = w.s.issues.store().clone();
        async move { store.report_full(t, i).await.unwrap().unwrap() }
    };

    // The release after the close fails: the issue is closed but the hold stays.
    reports::RawCopy::hold(
        raw.as_ref(),
        &reports::report_raw_copy(t, Some(app), &report().await).unwrap(),
        Some(now + time::Duration::days(3)),
    )
    .await
    .unwrap();
    raw.fail_holds(true);
    w.update(&w.m(), i, json!({ "status": "closed" }))
        .await
        .unwrap();
    assert!(raw.hold_until(t, i).is_some());
    // While O-3b fails, the sweep fails too and keeps nothing of its own.
    let s1 = w.s.issues.sweep_reports(&w.s, crate::now()).await.unwrap();
    assert_eq!(s1.holds_synced, 0);
    // O-3b works again: the next sweep releases the hold.
    raw.fail_holds(false);
    let s2 = w.s.issues.sweep_reports(&w.s, crate::now()).await.unwrap();
    assert_eq!(s2.holds_synced, 1);
    assert!(raw.hold_until(t, i).is_none());
    assert_eq!(raw.released_count(t, i), 1);

    // A stale release (read in the closed state, at the close's generation) lands after the
    // reopen's own hold: O-3b ignores the older generation, so the open issue keeps its hold.
    let stale = reports::report_raw_copy(t, Some(app), &report().await).unwrap();
    w.update(&w.m(), i, json!({ "status": "open" }))
        .await
        .unwrap();
    assert!(raw.hold_until(t, i).is_some(), "the reopen holds again");
    reports::RawCopy::hold(raw.as_ref(), &stale, None)
        .await
        .unwrap();
    assert!(
        raw.hold_until(t, i).is_some(),
        "the stale release changed nothing"
    );
    w.s.issues.sweep_reports(&w.s, crate::now()).await.unwrap();
    assert_eq!(
        raw.hold_until(t, i),
        report().await.raw_copy_hold_until,
        "the sweep holds the open issue until the shown time"
    );

    // The close's release landed before the reopen's hold and the base retention had passed:
    // the raw copy is gone although the reopen showed a hold. The next sync shows none.
    w.update(&w.m(), i, json!({ "status": "closed" }))
        .await
        .unwrap();
    w.update(&w.m(), i, json!({ "status": "open" }))
        .await
        .unwrap();
    assert!(report().await.raw_copy_hold_until.is_some());
    let r = report().await;
    raw.expire_raw_copy(t, &r.visit_id, &r.reporter);
    w.s.issues.sweep_reports(&w.s, crate::now()).await.unwrap();
    assert!(report().await.raw_copy_hold_until.is_none());

    // A report older than 30 days is no longer synced (O-3b's ceiling has passed).
    let later = now + reports::MAX_RAW_COPY_HOLD + time::Duration::days(2);
    let s3 = w.s.issues.sweep_reports(&w.s, later).await.unwrap();
    assert_eq!(s3.holds_synced, 0);
}

/// Card X-2 (Kimi re-check 8): an allow that decrypted while another decision came in is
/// refused (`409 conflict`, hint `decision_changed`) and stores nothing, so an older allow
/// never undoes a newer refusal.
#[tokio::test]
async fn an_older_allow_never_undoes_a_newer_refusal() {
    let w = world().await;
    let raw = Arc::new(MemoryRawCopy::new());
    w.s.issues.set_raw_copy(raw.clone());
    let app = w.app().await;
    let token = crate::identity::secret::random_secret(reports::RECEIPT_TOKEN_PREFIX);
    let now = crate::now();
    let (issue, _, _) = seed_report(
        &w,
        app,
        &token,
        None,
        Some(now + reports::MAX_RAW_COPY_HOLD),
        Some(now + reports::DEFAULT_RECEIPT_LIFETIME),
        now,
    )
    .await;
    let store = w.s.issues.store().clone();
    let (t, i) = (w.team.id, issue.node.id);
    // A read the report (decision generation 0) and is decrypting.
    let read_by_a = store.report_full(t, i).await.unwrap().unwrap();
    // B refuses `customer` and completes.
    w.s.issues
        .decide_reveal(
            &w.s,
            DecideIssueReveal {
                token: token.clone(),
                request_id: None,
                fields: vec![FieldDecision {
                    field: "customer".into(),
                    choice: RevealChoice::Refuse,
                }],
            },
        )
        .await
        .unwrap();
    // A's allow arrives with the value it decrypted.
    let mut entries = std::collections::BTreeMap::new();
    entries.insert(
        "customer".to_string(),
        StoredReveal {
            values: vec![json!("late-allow@example.test")],
            pseudonyms: vec![crate::privacy::Pseudonym::parse("p_0123456789ab").unwrap()],
            allow_agents: false,
        },
    );
    let late = store
        .apply_reveal_decision(super::store::RevealDecisionWrite {
            tenant: t,
            issue_node_id: i,
            request_id: None,
            allowed: vec!["customer".into()],
            refused: vec![],
            revealed_entries: entries,
            now: crate::now(),
            expected_decision_gen: read_by_a.decision_gen,
        })
        .await;
    assert_eq!(api_hint(late).as_deref(), Some("decision_changed"));
    let after = store.report_full(t, i).await.unwrap().unwrap();
    assert!(after.refused_fields.contains(&"customer".to_string()));
    assert!(!after.revealed.to_string().contains("late-allow"));
}

mod monitoring {
    use super::*;
    use crate::runtime::{Environment, SecretValue};
    use crate::telemetry::{
        self as t, Attribute, Batch, LogBody, LogRecord, Severity, SourceIdentity,
    };

    async fn source(w: &World) -> SourceIdentity {
        SourceIdentity {
            tenant: w.team.id,
            app: w.app().await,
            deployment: Uuid::now_v7(),
            environment: Environment::Live,
        }
    }

    fn exception(value: &str) -> LogRecord {
        LogRecord {
            time: crate::now(),
            severity: Severity::Error,
            body: LogBody::Template {
                template: "Cannot save {order}".into(),
                fields: vec![Attribute::new("order", value)],
            },
            attributes: vec![
                Attribute::new("exception.type", "SaveError"),
                Attribute::new("exception.stacktrace", "at save (src/order.ts:42:5)"),
            ],
        }
    }

    async fn groups(w: &World, app: NodeId) -> Vec<Issue> {
        w.s.issues
            .list(
                &w.s,
                &w.o(),
                ListIssues {
                    filter: IssueFilter {
                        app: Some(app),
                        source: Some(IssueSource::Monitoring),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .items
    }

    async fn send(w: &World, id: &SourceIdentity, values: &[&str]) {
        w.s.telemetry
            .ingest(
                &w.s,
                id,
                Batch {
                    logs: values.iter().map(|v| exception(v)).collect(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }

    /// Kimi review 1, finding 1: one batch files at most MAX_NEW_GROUPS_PER_BATCH new groups
    /// under the app's admission lock; the other new fingerprints of the batch count under the
    /// app's hourly "more new errors" parent, and known groups keep their own issue.
    #[tokio::test]
    async fn one_batch_files_a_bounded_number_of_new_groups() {
        let w = world().await;
        let id = source(&w).await;
        let n = super::super::errors::MAX_NEW_GROUPS_PER_BATCH + 8;
        let logs = (0..n)
            .map(|i| {
                let mut r = exception("o-1");
                r.attributes[0] = Attribute::new("exception.type", format!("Kind{i}Error"));
                r
            })
            .collect();
        w.s.telemetry
            .ingest(
                &w.s,
                &id,
                Batch {
                    logs,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let rows = groups(&w, id.app).await;
        let more: Vec<_> = rows
            .iter()
            .filter(|r| r.content.title == "More new errors this hour")
            .collect();
        assert_eq!(more.len(), 1);
        assert_eq!(more[0].counts.as_ref().unwrap().occurrences, 8);
        assert_eq!(
            rows.len(),
            super::super::errors::MAX_NEW_GROUPS_PER_BATCH + 1
        );
    }

    #[tokio::test]
    async fn counts_do_not_version_and_a_closed_issue_regresses() {
        let w = world().await;
        let id = source(&w).await;
        send(
            &w,
            &SourceIdentity {
                environment: Environment::Preview,
                ..id
            },
            &["first"],
        )
        .await;
        assert!(groups(&w, id.app).await.is_empty());
        send(&w, &id, &["first", "second"]).await;
        let before = groups(&w, id.app).await.pop().unwrap();
        let fp = before.content.links.fingerprint.as_deref().unwrap();
        assert_eq!(fp.len(), 32);
        assert!(
            fp.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        send(&w, &id, &["third"]).await;
        let rows = groups(&w, id.app).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].node.head_version, before.node.head_version);
        assert_eq!(rows[0].counts.as_ref().unwrap().occurrences, 3);
        assert_eq!(rows[0].node.parent_id, Some(w.folder));
        let closed = w
            .update(
                &w.m(),
                before.node.id,
                json!({"status":"closed","muted":true}),
            )
            .await
            .unwrap();
        send(&w, &id, &["fourth"]).await;
        let after = w.s.issues.get(&w.s, &w.o(), before.node.id).await.unwrap();
        assert_eq!(after.content.status, IssueStatus::Regressed);
        assert_eq!(after.content.muted_until, closed.content.muted_until);
        let counts = after.counts.unwrap();
        assert_eq!(counts.occurrences, 4);
        assert!(counts.first_seen_at <= counts.last_seen_at);
        assert_eq!(counts.trend.len(), 24);
        assert_eq!(counts.trend.iter().sum::<i64>(), 4);
        let entries = w.s.journal.read(&w.o(), None, 1000).await.unwrap();
        let change = entries
            .items
            .iter()
            .find(|e| {
                e.node_id == Some(before.node.id)
                    && e.event == crate::journal::EventType::IssueStatusChanged
                    && e.data["reason"] == "regressed"
            })
            .unwrap();
        assert_eq!(change.actor.actor.kind, PrincipalKind::App);
        assert_eq!(change.actor.actor.id.0, id.app.0);
        assert!(change.actor.on_behalf_of.is_none());
        let page =
            w.s.issues
                .events_of(
                    &w.s,
                    &w.o(),
                    before.node.id,
                    PageRequest {
                        limit: Some(2),
                        cursor: None,
                    },
                )
                .await
                .unwrap();
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0]["error"]["frames"][0]["file"], "src/order.ts");
        assert!(!page.items.iter().any(|e| e.to_string().contains("fourth")));
        let next =
            w.s.issues
                .events_of(
                    &w.s,
                    &w.o(),
                    before.node.id,
                    PageRequest {
                        limit: Some(2),
                        cursor: page.next_cursor,
                    },
                )
                .await
                .unwrap();
        assert_eq!(next.items.len(), 2);
        assert_ne!(page.items[0]["id"], next.items[0]["id"]);
        assert!(next.next_cursor.is_none());
    }

    /// Reproducible load for comparing flush transactions with occurrences. Each request
    /// waits for its counts. The worker emits its transaction and occurrence totals at debug.
    #[tokio::test]
    #[ignore = "timing run for the monitoring write-rate check"]
    async fn monitoring_count_load() {
        let w = world().await;
        let id = source(&w).await;
        let started = std::time::Instant::now();
        let requests = (0..32).map(|_| {
            let batch = Batch {
                logs: (0..256).map(|_| exception("same")).collect(),
                ..Default::default()
            };
            w.s.telemetry.ingest(&w.s, &id, batch)
        });
        for report in futures::future::join_all(requests).await {
            assert_eq!(report.unwrap().stored_logs, 256);
        }
        let rows = groups(&w, id.app).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].counts.as_ref().unwrap().occurrences, 8192);
        let flushes = w.s.telemetry.monitoring_flushes();
        assert!((1..=32).contains(&flushes));
        eprintln!(
            "32 requests, 8192 occurrences, {flushes} counter transactions, elapsed {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn forged_browser_fingerprints_are_capped_in_the_sender_app_and_hour() {
        let w = world().await;
        let id = source(&w).await;
        let other = source(&w).await;
        let other_tenant = TenantId::new();
        let key = Uuid::now_v7().simple().to_string();
        let proof =
            t::source::BrowserSourceAuthenticator::with_token(SecretValue::new(key.clone()))
                .authenticate(Some(&t::source::BearerToken::new(key)))
                .unwrap();
        let meta = t::BrowserMeta {
            app_host: None,
            browser: None,
            user: "pairwise:abcdefghijklmnopqrstuv".into(),
            visit: String::new(),
        };
        let batch = |start, end| t::BrowserBatchInput {
            logs: (start..end)
                .map(|i| {
                    let mut record = exception("value");
                    record.attributes = vec![
                        Attribute::new(
                            "exception.stacktrace",
                            format!("at save (src/order.ts:{i}:2)"),
                        ),
                        Attribute::new(t::ATTR_TENANT, other_tenant.to_string()),
                        Attribute::new(t::ATTR_APP, other.app.to_string()),
                        Attribute::new(t::ATTR_SOURCE, "backend"),
                        Attribute::new(t::ATTR_ROLLBACK_SIGNAL, true),
                    ];
                    t::BrowserLogInput {
                        record,
                        kind: "error".into(),
                        route: Some("/orders".into()),
                        trace_id: None,
                    }
                })
                .collect(),
            ..Default::default()
        };
        w.s.telemetry
            .ingest_browser(&w.s, &proof, &id, &meta, batch(1, 25), Arc::new(vec![]))
            .await
            .unwrap();
        let rows = groups(&w, id.app).await;
        assert_eq!(rows.len(), 21);
        let overflow = rows
            .iter()
            .find(|r| r.content.title == "Additional browser errors this hour")
            .unwrap();
        assert_eq!(overflow.counts.as_ref().unwrap().occurrences, 4);
        assert_eq!(overflow.counts.as_ref().unwrap().users, 1);
        let events =
            w.s.issues
                .events_of(&w.s, &w.o(), overflow.node.id, PageRequest::default())
                .await
                .unwrap();
        assert_eq!(events.items.len(), 4);
        assert_eq!(events.items[0]["user"]["$ruum"], "pseudonym");
        let store = w.s.telemetry.store();
        let filter = t::TelemetryFilter::app(id.app);
        let read = store.read(id.tenant, &filter).await.unwrap();
        assert_eq!(read.logs.len(), 24);
        assert!(read.logs.iter().all(|l| !t::counts_for_rollback(l)));
        assert!(
            store
                .read(other_tenant, &filter)
                .await
                .unwrap()
                .logs
                .is_empty()
        );
        assert!(groups(&w, other.app).await.is_empty());
        w.s.telemetry
            .ingest_browser(&w.s, &proof, &other, &meta, batch(1, 2), Arc::new(vec![]))
            .await
            .unwrap();
        assert_eq!(groups(&w, other.app).await.len(), 1);
    }

    #[tokio::test]
    async fn sixth_new_error_in_publish_window_groups_all_six_children() {
        let w = world().await;
        let id = source(&w).await;
        let at = crate::now();
        for n in 0..7 {
            let fp = format!("{n:032x}");
            w.s.issues
                .route_error(
                    &w.s,
                    &id,
                    &super::errors::Group {
                        fp: &fp,
                        title: "Runtime error",
                        kind: "Exception",
                        template: "",
                        location: None,
                        browser: false,
                    },
                    at,
                    Some(at - time::Duration::minutes(1)),
                    true,
                    &mut Default::default(),
                    None,
                    &mut false,
                )
                .await
                .unwrap();
            if n == 4 {
                assert_eq!(groups(&w, id.app).await.len(), 5);
            }
        }
        let rows = groups(&w, id.app).await;
        assert_eq!(rows.len(), 8);
        let parent = rows
            .iter()
            .find(|r| r.content.links.parent_issue_id.is_none())
            .unwrap();
        assert_eq!(parent.content.links.deployment_id, Some(id.deployment));
        assert_eq!(
            rows.iter()
                .filter(|r| r.content.links.parent_issue_id == Some(parent.node.id.0))
                .count(),
            7
        );
    }

    /// Review of O-3a, finding 3: a batch whose fingerprints all have groups never takes the
    /// app's admission lock; only a new fingerprint does.
    #[tokio::test]
    async fn known_fingerprints_take_no_admission_lock() {
        let w = world().await;
        let id = source(&w).await;
        send(&w, &id, &["first"]).await;
        assert_eq!(w.s.telemetry.monitoring_admissions(), 1);
        send(&w, &id, &["second", "third"]).await;
        assert_eq!(w.s.telemetry.monitoring_admissions(), 1);
        let rows = groups(&w, id.app).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].counts.as_ref().unwrap().occurrences, 3);
        let mut other = exception("fourth");
        other.attributes[0] = Attribute::new("exception.type", "OtherError");
        w.s.telemetry
            .ingest(
                &w.s,
                &id,
                Batch {
                    logs: vec![other],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(w.s.telemetry.monitoring_admissions(), 2);
        assert_eq!(groups(&w, id.app).await.len(), 2);
    }

    /// Review of O-3a, finding 5: the browser of an issue event is the gateway's family from
    /// the request envelope, only from the allow-list; a page's own `browser.name` or
    /// `ruum.browser.name` never shows.
    #[tokio::test]
    async fn the_event_browser_is_the_gateway_family_only() {
        let w = world().await;
        let key = Uuid::now_v7().simple().to_string();
        let proof =
            t::source::BrowserSourceAuthenticator::with_token(SecretValue::new(key.clone()))
                .authenticate(Some(&t::source::BearerToken::new(key)))
                .unwrap();
        let mut seen = Vec::new();
        for family in [Some("Firefox"), Some("Netscape"), None] {
            let id = source(&w).await;
            let meta = t::BrowserMeta {
                app_host: None,
                browser: family.map(str::to_owned),
                user: "pairwise:abcdefghijklmnopqrstuv".into(),
                visit: String::new(),
            };
            let mut record = exception("value");
            record.attributes.extend([
                Attribute::new("browser.name", "Forged"),
                Attribute::new("ruum.browser.name", "Edge"),
                Attribute::new("user_agent.original", "Mozilla/5.0 (forged) Full/1.0"),
            ]);
            let input = t::BrowserBatchInput {
                logs: vec![t::BrowserLogInput {
                    record,
                    kind: "error".into(),
                    route: None,
                    trace_id: None,
                }],
                ..Default::default()
            };
            w.s.telemetry
                .ingest_browser(&w.s, &proof, &id, &meta, input, Arc::new(vec![]))
                .await
                .unwrap();
            let issue = groups(&w, id.app).await.pop().unwrap();
            let events =
                w.s.issues
                    .events_of(&w.s, &w.o(), issue.node.id, PageRequest::default())
                    .await
                    .unwrap();
            assert_eq!(events.items.len(), 1);
            assert!(!events.items[0].to_string().contains("Forged"));
            seen.push(events.items[0]["browser"].clone());
        }
        assert_eq!(seen, vec![json!("Firefox"), json!(null), json!(null)]);
    }

    /// Kimi re-check 4, finding 4: the same error type gives the same group before and after
    /// a person confirms `exception.type` as `normal`.
    #[tokio::test]
    async fn confirming_the_type_field_keeps_the_group() {
        let w = world().await;
        let id = source(&w).await;
        send(&w, &id, &["before"]).await;
        w.s.telemetry
            .confirm_fields(
                &w.s,
                &w.o(),
                id.app,
                vec![crate::telemetry::query::ConfirmItem {
                    field: "exception.type".into(),
                    kind: "log_field".into(),
                    class: "normal".into(),
                }],
            )
            .await
            .unwrap();
        send(&w, &id, &["after"]).await;
        let rows = groups(&w, id.app).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].counts.as_ref().unwrap().occurrences, 2);
    }

    /// Backlog T-202: when four busy tenants fill the 8-connection admission lock pool, a fifth
    /// tenant's batch with a new unknown fingerprint still succeeds and stores its unrouted
    /// record with `ruum.issue.unmapped = "true"` instead of failing with `503`, while known
    /// fingerprints in the same batch still route to their issue.
    #[tokio::test]
    async fn five_busy_tenants_admission_timeout_stores_unmapped_instead_of_503() {
        let w = world().await;
        w.s.issues
            .store()
            .configure_test_admission_pool(8, std::time::Duration::from_millis(60));
        let id = source(&w).await;
        // Seed one known fingerprint for tenant 5.
        send(&w, &id, &["known-before"]).await;
        assert_eq!(groups(&w, id.app).await.len(), 1);

        // Four other busy tenants hold all 8 admission lock slots (2 per tenant).
        let mut held = Vec::new();
        for _ in 0..4 {
            let busy_tenant = TenantId::new();
            held.push(
                w.s.issues
                    .store()
                    .lock_error_groups(busy_tenant, NodeId::new())
                    .await
                    .unwrap(),
            );
            held.push(
                w.s.issues
                    .store()
                    .lock_error_groups(busy_tenant, NodeId::new())
                    .await
                    .unwrap(),
            );
        }

        // Tenant 5 sends a batch with both the known error and a brand-new unknown error.
        let mut unknown = exception("new-failure");
        unknown.attributes = vec![
            Attribute::new("exception.type", "NewError"),
            Attribute::new("exception.stacktrace", "at boom (src/new_bug.ts:99:1)"),
        ];
        w.s.telemetry
            .ingest(
                &w.s,
                &id,
                Batch {
                    logs: vec![exception("known-during"), unknown],
                    ..Default::default()
                },
            )
            .await
            .expect("admission timeout must not fail the ingest with 503");

        let stored =
            w.s.telemetry
                .store()
                .read(id.tenant, &t::TelemetryFilter::app(id.app))
                .await
                .unwrap();
        assert_eq!(stored.logs.len(), 3, "all logs must be stored");
        let unmapped_count = stored
            .logs
            .iter()
            .filter(|l| {
                l.attributes
                    .iter()
                    .any(|a| a.key == "ruum.issue.unmapped" && a.value.as_text() == Some("true"))
            })
            .count();
        assert_eq!(
            unmapped_count, 1,
            "the unrouted record must carry ruum.issue.unmapped = true"
        );
        // The app's author still sees the error in the app's log, as an error with its text.
        let ctx = w.m();
        let page =
            w.s.telemetry
                .search_logs(
                    &w.s,
                    &ctx,
                    id.app,
                    t::query::LogQuery {
                        level: Some(Severity::Error),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        assert_eq!(page.items.len(), 3);
        // The known group still received its second occurrence without taking the lock.
        let rows = groups(&w, id.app).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].counts.as_ref().unwrap().occurrences, 2);
        // The next batch with the error files its issue: nothing is hidden for good.
        drop(held);
        let mut again = exception("new-failure");
        again.attributes = vec![
            Attribute::new("exception.type", "NewError"),
            Attribute::new("exception.stacktrace", "at boom (src/new_bug.ts:99:1)"),
        ];
        let batch = Batch {
            logs: vec![again],
            ..Default::default()
        };
        w.s.telemetry.ingest(&w.s, &id, batch).await.unwrap();
        assert_eq!(groups(&w, id.app).await.len(), 2);
    }

    /// Kimi review of TELE-KEEP, finding 4: a batch of distinct new errors looks for at most
    /// MAX_ROUTED_PER_BATCH groups and the overflow parent once, and every record is stored:
    /// with the admission lock and also while the lock is not free.
    #[tokio::test]
    async fn admission_timeout_keeps_the_limit_of_group_lookups() {
        let limit = super::super::errors::MAX_ROUTED_PER_BATCH;
        for busy in [true, false] {
            let w = world().await;
            let store = w.s.issues.store();
            store.configure_test_admission_pool(1, std::time::Duration::from_millis(60));
            let id = source(&w).await;
            let _held = if busy {
                let lock = store.lock_error_groups(TenantId::new(), NodeId::new());
                Some(lock.await.unwrap())
            } else {
                None
            };
            let n = 2 * limit;
            let logs = (0..n)
                .map(|i| {
                    let mut r = exception("o-1");
                    r.attributes[0] = Attribute::new("exception.type", format!("Kind{i}Error"));
                    r
                })
                .collect();
            let batch = Batch {
                logs,
                ..Default::default()
            };
            let before = store.test_error_group_reads();
            let report = w.s.telemetry.ingest(&w.s, &id, batch).await.unwrap();
            let reads = store.test_error_group_reads() - before;
            assert_eq!(report.stored_logs, n as u64);
            assert_eq!(w.s.telemetry.monitoring_admissions(), 1);
            // With the lock, the first new error is read again under it.
            assert_eq!(reads, limit + 1 + usize::from(!busy), "busy: {busy}");
            assert_eq!(groups(&w, id.app).await.is_empty(), busy);
        }
    }

    /// Kimi review of TELE-KEEP, round 2, finding 3: a batch that the meter refuses leaves no issue,
    /// node, version or journal entry behind, because the room for the charge comes first.
    #[tokio::test]
    async fn a_full_meter_leaves_no_issue_behind() {
        use crate::usage::buffer::BufferedSink;
        use crate::usage::memory::MemoryUsageStore;
        use crate::usage::quota::Room;
        use crate::usage::{MemoryUsageSink, UsageSink};

        let mut w = world().await;
        let telemetry = |w: &World, usage: Arc<dyn UsageSink>| {
            let keys = (*w.s.tenant_keys).clone();
            Arc::new(t::query::TelemetryService::memory(keys, usage, None))
        };
        let full = Room {
            all: 0,
            shared: 0,
            tenant: 0,
            reserved: 0,
        };
        let usage = BufferedSink::with_room(Arc::new(MemoryUsageStore::new()), full);
        w.s.telemetry = telemetry(&w, Arc::new(usage));
        let id = source(&w).await;
        let batch = || Batch {
            logs: (0..3)
                .map(|i| {
                    let mut r = exception("o-1");
                    r.attributes[0] = Attribute::new("exception.type", format!("Kind{i}Error"));
                    r
                })
                .collect(),
            ..Default::default()
        };
        let journal = || async {
            let page = w.s.journal.read(&w.o(), None, 1000).await.unwrap();
            page.items.len()
        };
        let before = journal().await;
        let refused = w.s.telemetry.ingest(&w.s, &id, batch()).await;
        assert!(refused.is_err(), "a full meter must refuse the batch");
        assert!(groups(&w, id.app).await.is_empty());
        assert_eq!(journal().await, before);
        let filter = t::TelemetryFilter::app(id.app);
        let stored = w.s.telemetry.store().read(id.tenant, &filter).await;
        assert!(stored.unwrap().is_empty());

        // With room the same batch files its issues.
        w.s.telemetry = telemetry(&w, Arc::new(MemoryUsageSink::new()));
        w.s.telemetry.ingest(&w.s, &id, batch()).await.unwrap();
        assert_eq!(groups(&w, id.app).await.len(), 3);
    }

    /// Kimi's re-check of TELE-KEEP: a request that is cancelled while its errors are routed (the gRPC
    /// timeout) is charged, because it may have made issues already.
    #[tokio::test]
    async fn a_batch_cancelled_while_it_is_routed_is_charged() {
        use crate::usage::{Charged, MemoryUsageSink, Meter};
        use std::time::Duration;

        let mut w = world().await;
        let usage = Arc::new(MemoryUsageSink::default());
        let keys = (*w.s.tenant_keys).clone();
        w.s.telemetry = Arc::new(t::query::TelemetryService::memory(
            keys,
            usage.clone(),
            None,
        ));
        let id = source(&w).await;
        // The routing waits for the admission lock, which another app holds.
        let store = w.s.issues.store();
        store.configure_test_admission_pool(1, Duration::from_secs(60));
        let lock = store.lock_error_groups(TenantId::new(), NodeId::new());
        let _held = lock.await.unwrap();
        let batch = Batch {
            logs: vec![exception("cancelled")],
            ..Default::default()
        };
        let sent = w.s.telemetry.ingest(&w.s, &id, batch);
        let cut = tokio::time::timeout(Duration::from_millis(500), sent).await;
        assert!(cut.is_err(), "the batch must still wait");
        assert_eq!(w.s.telemetry.monitoring_admissions(), 1);
        assert!(usage.total(id.tenant, id.app, Charged::App, Meter::TelemetryBytes) > 0);
        assert_eq!(usage.events(), 1);
    }

    /// Backlog T-202: a batch refused during monitoring preparation is not charged to
    /// `Meter::TelemetryBytes`.
    #[tokio::test]
    async fn a_refused_batch_is_not_charged() {
        use crate::usage::{Charged, MemoryUsageSink, Meter};

        let mut w = world().await;
        let usage = Arc::new(MemoryUsageSink::default());
        let keys = (*w.s.tenant_keys).clone();
        w.s.telemetry = Arc::new(t::query::TelemetryService::memory(
            keys,
            usage.clone(),
            None,
        ));
        let id = source(&w).await;
        w.s.issues.store().set_test_fail_error_groups(true);
        let res =
            w.s.telemetry
                .ingest(
                    &w.s,
                    &id,
                    Batch {
                        logs: vec![exception("refused")],
                        ..Default::default()
                    },
                )
                .await;
        assert!(
            res.is_err(),
            "monitoring store failure must refuse the batch"
        );
        assert_eq!(
            usage.total(id.tenant, id.app, Charged::App, Meter::TelemetryBytes),
            0,
            "a refused batch must not be charged"
        );

        // Positive control: once the store recovers, the retried batch succeeds and is charged once.
        w.s.issues.store().set_test_fail_error_groups(false);
        w.s.telemetry
            .ingest(
                &w.s,
                &id,
                Batch {
                    logs: vec![exception("accepted")],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(usage.total(id.tenant, id.app, Charged::App, Meter::TelemetryBytes) > 0);
    }

    /// Backlog T-589: when the routing of a batch fails after it wrote an issue, the batch is stored
    /// and charged once and its errors that were not routed yet have no issue, so nobody sends it again.
    /// A batch whose routing fails before any write is refused and not charged (T-202).
    async fn a_failed_routing_after_a_write_keeps_the_batch(
        usage_store: Arc<dyn crate::usage::store::UsageStore>,
    ) {
        use crate::usage::Meter;
        use crate::usage::buffer::BufferedSink;

        let mut w = world().await;
        let sink = Arc::new(BufferedSink::new(usage_store.clone()));
        let keys = (*w.s.tenant_keys).clone();
        w.s.telemetry = Arc::new(t::query::TelemetryService::memory(keys, sink.clone(), None));
        let id = source(&w).await;
        let charged = || async {
            sink.flush().await;
            let now = crate::now();
            let hours = time::Duration::hours(2);
            let totals = usage_store.totals(id.tenant, now - hours, now + hours);
            totals.await.unwrap().get(Meter::TelemetryBytes)
        };
        let stored = || async {
            let filter = t::TelemetryFilter::app(id.app);
            let all =
                w.s.telemetry
                    .store()
                    .read(id.tenant, &filter)
                    .await
                    .unwrap();
            let unmapped = all.logs.iter().filter(|l| {
                let mut a = l.attributes.iter();
                a.any(|a| a.key == "ruum.issue.unmapped" && a.value.as_text() == Some("true"))
            });
            (all.logs.len(), unmapped.count())
        };
        // Sends one batch with an error of each kind; the search for a group fails after `reads`.
        let send = |kinds: &'static [&'static str], reads: Option<usize>| {
            let w = &w;
            async move {
                let logs = kinds.iter().map(|kind| {
                    let mut r = exception("o-1");
                    r.attributes[0] = Attribute::new("exception.type", *kind);
                    r
                });
                let batch = Batch {
                    logs: logs.collect(),
                    ..Default::default()
                };
                let store = w.s.issues.store();
                store.set_test_fail_error_groups_after(reads);
                let sent = w.s.telemetry.ingest(&w.s, &id, batch).await;
                store.set_test_fail_error_groups_after(None);
                sent.map(|r| r.bytes as i64)
            }
        };

        // The first error makes its issue (read before and under the lock); the search for the
        // second one fails, and the third is not looked for.
        let first = send(&["FirstError", "SecondError", "ThirdError"], Some(2)).await;
        let mut total = first.expect("a batch that made an issue is not refused");
        assert!(total > 0);
        assert_eq!(charged().await, total);
        assert_eq!(stored().await, (3, 2));
        let filed = groups(&w, id.app).await;
        assert_eq!(filed.len(), 1);
        assert_eq!(filed[0].counts.as_ref().unwrap().occurrences, 1);

        // A group that is only read is no write: the batch is refused, stores nothing and costs
        // nothing.
        let refused = send(&["FirstError", "SecondError"], Some(1)).await;
        assert!(refused.is_err());
        assert_eq!(charged().await, total);
        assert_eq!(stored().await, (3, 2));
        // The sender sends it again: it is charged once, and the second error gets its issue.
        total += send(&["FirstError", "SecondError"], None).await.unwrap();
        assert_eq!(charged().await, total);
        assert_eq!(stored().await, (5, 2));
        assert_eq!(groups(&w, id.app).await.len(), 2);

        // A closed issue that the batch opens again is a write too.
        let closed = w
            .update(&w.m(), filed[0].node.id, json!({ "status": "closed" }))
            .await
            .unwrap();
        assert_eq!(closed.content.status, IssueStatus::Closed);
        total += send(&["FirstError", "FourthError"], Some(1)).await.unwrap();
        assert_eq!(charged().await, total);
        assert_eq!(stored().await, (7, 3));
        let now = groups(&w, id.app).await;
        let again = now.iter().find(|i| i.node.id == filed[0].node.id);
        assert_eq!(again.unwrap().content.status, IssueStatus::Regressed);

        // A node that is stored although its creation answers with an error is a write too, for the
        // first batch and for the next one, which finds the node there.
        w.mem_nodes.fail_next_create_after_commit();
        for n in 1..=2 {
            total += send(&["FifthError"], None).await.unwrap();
            assert_eq!(charged().await, total);
            assert_eq!(stored().await, (7 + n, 3 + n));
        }
    }

    #[tokio::test]
    async fn a_failed_routing_after_a_write_keeps_the_batch_in_memory() {
        a_failed_routing_after_a_write_keeps_the_batch(Arc::new(
            crate::usage::memory::MemoryUsageStore::new(),
        ))
        .await;
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn a_failed_routing_after_a_write_keeps_the_batch_in_postgres(pool: sqlx::PgPool) {
        a_failed_routing_after_a_write_keeps_the_batch(Arc::new(
            crate::usage::postgres::PgUsageStore::new(pool),
        ))
        .await;
    }
}

/// Card G-4: the core side of the report origin (`issues::app_reports`) on the memory
/// services: only the reporter's own visit, `include` only with a raw copy and only into the
/// issue, a receipt token once for a reporter who is not a member, the ERR-1 reference.
mod report_origin {
    use super::*;
    use crate::identity::app_sign_in::wire::{AppReportWire, ReportVisitWire};
    use crate::identity::app_sign_in::{AppEnv, pairwise};
    use crate::issues::app_reports::{self, Reporter};
    use crate::runtime::{Environment, SecretValue};
    use crate::telemetry::raw_copy::{RecordId, Visit};
    use crate::telemetry::{self as t, Attribute, LogBody, LogRecord, Severity, SourceIdentity};

    struct Scene {
        w: World,
        id: SourceIdentity,
        proof: t::source::BrowserSource,
    }

    async fn scene(raw_copy_days: u32) -> Scene {
        let w = world().await;
        let app = w.app().await;
        if raw_copy_days > 0 {
            let store = w.s.apps.store();
            let row = store.get_app(w.team.id, app).await.unwrap().unwrap();
            let mut settings = row.settings.clone();
            settings.raw_copy_days = raw_copy_days;
            store
                .update_settings(&w.o(), app, &row.settings, &settings, json!({}))
                .await
                .unwrap()
                .unwrap();
        }
        let key = Uuid::now_v7().simple().to_string();
        let proof =
            t::source::BrowserSourceAuthenticator::with_token(SecretValue::new(key.clone()))
                .authenticate(Some(&t::source::BearerToken::new(key)))
                .unwrap();
        Scene {
            id: SourceIdentity {
                tenant: w.team.id,
                app,
                deployment: Uuid::now_v7(),
                environment: Environment::Live,
            },
            w,
            proof,
        }
    }

    impl Scene {
        async fn subject(&self, user: UserId) -> String {
            let key = self
                .w
                .s
                .tenant_keys
                .tenant_key(self.id.tenant)
                .await
                .unwrap();
            pairwise(key.as_bytes(), self.id.app, user.0)
        }

        /// One browser error of `user` in `visit` with the personal field `order` = `value`.
        async fn browse(
            &self,
            user: &str,
            visit: &str,
            raw: Option<Uuid>,
            value: &str,
        ) -> Vec<RecordId> {
            let meta = t::BrowserMeta {
                app_host: None,
                browser: None,
                user: user.into(),
                visit: visit.into(),
            };
            let input = t::BrowserBatchInput {
                logs: vec![t::BrowserLogInput {
                    record: LogRecord {
                        time: crate::now(),
                        severity: Severity::Error,
                        body: LogBody::Template {
                            template: "Cannot save {order}".into(),
                            fields: vec![Attribute::new("order", value)],
                        },
                        attributes: vec![],
                    },
                    kind: "error".into(),
                    route: Some("/orders".into()),
                    trace_id: None,
                }],
                ..Default::default()
            };
            // As the internal route: only a pairwise subject makes a raw-copy visit.
            let v = raw.and_then(|id| Visit::new(self.id, user, id).ok());
            self.w
                .s
                .telemetry
                .ingest_browser_visit(
                    &self.w.s,
                    &self.proof,
                    &self.id,
                    &meta,
                    input,
                    Arc::new(vec![]),
                    v.as_ref(),
                )
                .await
                .unwrap()
                .1
        }

        fn visit(&self, visit: &str, visit_id: Uuid, records: Vec<RecordId>) -> ReportVisitWire {
            ReportVisitWire {
                tenant_id: self.id.tenant,
                app_id: self.id.app,
                deployment_id: self.id.deployment,
                environment: AppEnv::Live,
                session: None,
                anonymous: None,
                visit: visit.into(),
                visit_id,
                traces: vec![],
                records,
            }
        }

        fn report(&self, visit: ReportVisitWire, choices: &[(&str, &str)]) -> AppReportWire {
            AppReportWire {
                visit,
                description: "The order page froze\nafter saving".into(),
                context: json!({ "route": "/orders?id=5", "browser": "Firefox", "x": "y" }),
                choices: choices
                    .iter()
                    .map(|(a, b)| (a.to_string(), b.to_string()))
                    .collect(),
                attach_logs: true,
                records: None,
                email: None,
                error_reference: Some("7K3QX9M2AB".into()),
            }
        }
    }

    #[tokio::test]
    async fn a_member_includes_only_own_values_into_the_issue() {
        let sc = scene(7).await;
        let alice = sc.subject(sc.w.member).await;
        let bob = sc.subject(sc.w.owner).await;
        let (va, vb) = (Uuid::now_v7(), Uuid::now_v7());
        let mine = sc
            .browse(&alice, "v_alice", Some(va), "alice-order-17")
            .await;
        assert_eq!(mine.len(), 1, "a signed-in visit keeps a raw copy (T-168)");
        let theirs = sc.browse(&bob, "v_bob", Some(vb), "bob-order-99").await;
        assert_eq!(theirs.len(), 1);
        // Bob's record in Alice's visit (another visitor, same visit hash) is never offered.
        let _ = sc
            .browse(&bob, "v_alice", Some(va), "bob-in-alice-visit")
            .await;
        let reporter = Reporter {
            subject: alice.clone(),
            user: Some(sc.w.member),
        };
        // A gateway map that names another visitor's locator changes nothing: no stored
        // record of Alice's visit matches it.
        let mut records = mine.clone();
        records.extend(theirs.clone());
        let visit = sc.visit("v_alice", va, records);
        let p = app_reports::preview(&sc.w.s, &visit, &reporter)
            .await
            .unwrap();
        assert!(p.raw_copy);
        assert_eq!(p.records.len(), 1);
        let text = serde_json::to_string(&p).unwrap();
        assert!(text.contains("alice-order-17"), "{text}");
        assert!(!text.contains("bob-order-99") && !text.contains("bob-in-alice-visit"));
        assert_eq!(p.records[0].personal_fields[0].field, "order");
        let mut report = sc.report(visit, &[("order", "include"), ("someone", "include")]);
        report.records = Some(p.records.iter().filter_map(|r| r.id.clone()).collect());
        let filed = app_reports::file(&sc.w.s, report, &reporter).await.unwrap();
        assert!(
            filed.receipt_token.is_none(),
            "a member gets no receipt token"
        );
        let issue_id = NodeId(filed.issue_id.expect("a member sees the issue"));
        let row =
            sc.w.s
                .issues
                .store()
                .report_full(sc.id.tenant, issue_id)
                .await
                .unwrap()
                .unwrap();
        let revealed = row.revealed.to_string();
        assert!(revealed.contains("alice-order-17"), "{revealed}");
        assert!(!revealed.contains("bob"), "{revealed}");
        assert_eq!(row.choices, json!({ "order": "include" }));
        assert!(row.raw_copy_hold_until.is_some(), "the visit is held");
        assert_eq!(row.visit_id, va.simple().to_string());
        assert_eq!(
            row.context,
            json!({ "route": "/orders", "browser": "Firefox" })
        );
        assert_eq!(row.records, 1);
        let issue =
            sc.w.s
                .issues
                .get(&sc.w.s, &sc.w.o(), issue_id)
                .await
                .unwrap();
        assert_eq!(issue.content.source, IssueSource::Report);
        assert_eq!(
            issue.content.links.error_reference.as_deref(),
            Some("7K3QX9M2AB")
        );
        assert_eq!(issue.content.title, "The order page froze");
    }

    impl Scene {
        /// One browser record of `user` in the visit `v_priv2` with a raw copy under `visit`.
        async fn log(&self, user: &str, visit: Uuid, body: LogBody) -> Vec<RecordId> {
            let meta = t::BrowserMeta {
                app_host: None,
                browser: None,
                user: user.into(),
                visit: "v_priv2".into(),
            };
            let input = t::BrowserBatchInput {
                logs: vec![t::BrowserLogInput {
                    record: LogRecord {
                        time: crate::now(),
                        severity: Severity::Error,
                        body,
                        attributes: vec![],
                    },
                    kind: "error".into(),
                    route: Some("/orders".into()),
                    trace_id: None,
                }],
                ..Default::default()
            };
            let v = Visit::new(self.id, user, visit).unwrap();
            self.w
                .s
                .telemetry
                .ingest_browser_visit(
                    &self.w.s,
                    &self.proof,
                    &self.id,
                    &meta,
                    input,
                    Arc::new(vec![]),
                    Some(&v),
                )
                .await
                .unwrap()
                .1
        }

        async fn row(
            &self,
            filed: &crate::identity::app_sign_in::wire::AppReportFiled,
        ) -> crate::issues::store::FullReportRow {
            self.w
                .s
                .issues
                .store()
                .report_full(self.id.tenant, NodeId(filed.issue_id.expect("a member")))
                .await
                .unwrap()
                .unwrap()
        }

        async fn member(&self) -> Reporter {
            Reporter {
                subject: self.subject(self.w.member).await,
                user: Some(self.w.member),
            }
        }
    }

    /// A report of a reporter who saw the preview of `visit` just before.
    async fn after_preview(
        sc: &Scene,
        me: &Reporter,
        visit: ReportVisitWire,
        choices: &[(&str, &str)],
    ) -> AppReportWire {
        let p = app_reports::preview(&sc.w.s, &visit, me).await.unwrap();
        let mut report = sc.report(visit, choices);
        report.records = Some(p.records.iter().filter_map(|r| r.id.clone()).collect());
        report
    }

    fn order_and_phone(order: &str) -> LogBody {
        LogBody::Template {
            template: "Cannot save {order} for {phone}".into(),
            fields: vec![
                Attribute::new("order", order),
                Attribute::new("phone", "5123 4567"),
            ],
        }
    }

    /// Review T-5, PV-4: "Remove" keeps nothing of the value and never makes its encrypted
    /// original live longer. A field that the reporter may still allow keeps the hold.
    #[tokio::test]
    async fn a_removed_field_is_not_held() {
        let sc = scene(7).await;
        let me = sc.member().await;
        let id = Uuid::now_v7();
        let records = sc.log(&me.subject, id, order_and_phone("order-17")).await;
        let visit = sc.visit("v_priv2", id, records);

        let both = [("order", "remove"), ("phone", "remove")];
        let report = after_preview(&sc, &me, visit.clone(), &both).await;
        let filed = app_reports::file(&sc.w.s, report, &me).await.unwrap();
        let row = sc.row(&filed).await;
        assert!(row.raw_copy_hold_until.is_none(), "a removal held the copy");
        assert_eq!(row.raw_records, json!([]));
        assert_eq!(row.revealed, json!({}));

        let report = after_preview(&sc, &me, visit, &[("order", "remove")]).await;
        let filed = app_reports::file(&sc.w.s, report, &me).await.unwrap();
        let issue = NodeId(filed.issue_id.unwrap());
        let reopen =
            sc.w.s
                .issues
                .plan_report_hold_change(
                    &sc.w.s,
                    sc.id.tenant,
                    issue,
                    Some(sc.id.app),
                    IssueStatus::Closed,
                    IssueStatus::Open,
                    crate::now(),
                )
                .await
                .unwrap();
        let row = sc.row(&filed).await;
        // The other field can still be asked for, but only while the copy lives anyway: both
        // have one key, and the app keeps raw copies for 7 days.
        let until = row.raw_copy_hold_until.expect("the phone number is open");
        assert!(until <= row.created_at + time::Duration::days(7), "{until}");
        assert!(until > row.created_at + time::Duration::days(5), "{until}");
        assert_eq!(
            reopen,
            Some(crate::issues::store::ReportHoldChange::Reopen {
                hold_until: Some(until)
            }),
            "reopening holds the removed value longer"
        );
        assert_eq!(
            row.raw_records[0]["available_fields"],
            json!(["fields[1].phone"]),
            "the locator still names the removed field"
        );
    }

    /// Kimi review of TELE-KEEP: a preview and a reveal ask for the tenant's plan once, not once for
    /// each record.
    #[tokio::test]
    async fn the_plan_is_read_once_for_all_records() {
        use crate::issues::reports::{RawCopy, ReportRawCopy};
        let sc = scene(7).await;
        let me = sc.member().await;
        let id = Uuid::now_v7();
        let mut records = Vec::new();
        for order in ["order-1", "order-2", "order-3"] {
            records.extend(sc.log(&me.subject, id, order_and_phone(order)).await);
        }
        assert_eq!(records.len(), 3);
        let copies = sc.w.s.telemetry.raw_copies.clone();
        let reads = || {
            copies
                .plan_reads
                .swap(0, std::sync::atomic::Ordering::Relaxed)
        };
        reads();
        let visit = sc.visit("v_priv2", id, records.clone());
        let p = app_reports::preview(&sc.w.s, &visit, &me).await.unwrap();
        let text = serde_json::to_string(&p).unwrap();
        for order in ["order-1", "order-2", "order-3"] {
            assert!(text.contains(order), "{text}");
        }
        assert_eq!(reads(), 1);
        let copy = ReportRawCopy {
            tenant: sc.id.tenant,
            app: sc.id.app,
            subject: me.subject.clone(),
            visit: t::raw_copy::ReportVisit {
                visit: id,
                report: Uuid::now_v7(),
                filed_at: crate::now(),
            },
            records,
            generation: 0,
        };
        let shown = copies.reveal(&copy, &["order".into()]).await.unwrap();
        assert_eq!(shown["order"].len(), 3);
        assert_eq!(reads(), 1);
    }

    /// Review T-5, PV-4: a choice covers only values that the reporter saw. A record that
    /// arrives between the preview and the report is not attached, and its value is not shown.
    #[tokio::test]
    async fn a_record_after_the_preview_is_not_attached() {
        let sc = scene(7).await;
        let me = sc.member().await;
        let id = Uuid::now_v7();
        let mut records = sc.log(&me.subject, id, order_and_phone("seen-17")).await;
        let visit = sc.visit("v_priv2", id, records.clone());
        let p = app_reports::preview(&sc.w.s, &visit, &me).await.unwrap();
        let seen: Vec<String> = p.records.iter().filter_map(|r| r.id.clone()).collect();
        assert_eq!(seen.len(), 1);

        records.extend(sc.log(&me.subject, id, order_and_phone("unseen-99")).await);
        let mut report = sc.report(sc.visit("v_priv2", id, records), &[("order", "include")]);
        report.records = Some(seen);
        let filed = app_reports::file(&sc.w.s, report, &me).await.unwrap();
        let row = sc.row(&filed).await;
        assert_eq!(row.records, 1);
        let revealed = row.revealed.to_string();
        assert!(revealed.contains("seen-17"), "{revealed}");
        assert!(!revealed.contains("unseen-99"), "{revealed}");
    }

    /// The preview showed a record without its value (the raw copy did not open or its locator
    /// came later): the record is attached, the value is not covered by the choice.
    #[tokio::test]
    async fn a_value_that_the_preview_did_not_show_is_not_revealed() {
        let sc = scene(7).await;
        let me = sc.member().await;
        let id = Uuid::now_v7();
        let records = sc.log(&me.subject, id, order_and_phone("late-17")).await;
        let early = sc.visit("v_priv2", id, vec![]);
        let p = app_reports::preview(&sc.w.s, &early, &me).await.unwrap();
        assert!(
            p.records[0]
                .personal_fields
                .iter()
                .all(|f| f.value.is_none())
        );
        let mut report = sc.report(sc.visit("v_priv2", id, records), &[("order", "include")]);
        report.records = Some(p.records.iter().filter_map(|r| r.id.clone()).collect());
        let filed = app_reports::file(&sc.w.s, report, &me).await.unwrap();
        let row = sc.row(&filed).await;
        assert_eq!(row.records, 1);
        assert_eq!(row.revealed, json!({}));
        assert_eq!(row.choices["order"], json!("pseudonymise"));
        assert!(row.raw_copy_hold_until.is_none());
    }

    /// Kimi review of PRIV-2, findings 10, 12 and 13: the preview shows both values of a name
    /// that a record has twice; a report without the IDs of a preview reveals and holds nothing;
    /// a record whose raw copy went away after the preview stays, with its stand-ins.
    #[tokio::test]
    async fn only_shown_values_are_revealed() {
        let sc = scene(7).await;
        let me = sc.member().await;
        let id = Uuid::now_v7();
        let twice = LogBody::Template {
            template: "Merge {order}".into(),
            fields: vec![
                Attribute::new("order", "first-1"),
                Attribute::new("order", "second-2"),
            ],
        };
        let records = sc.log(&me.subject, id, twice).await;
        let visit = sc.visit("v_priv2", id, records);
        let p = app_reports::preview(&sc.w.s, &visit, &me).await.unwrap();
        assert_eq!(
            p.records[0].personal_fields[0].value.as_deref(),
            Some("first-1, second-2")
        );

        let old = sc.report(visit.clone(), &[("order", "include")]);
        let filed = app_reports::file(&sc.w.s, old, &me).await.unwrap();
        let row = sc.row(&filed).await;
        assert_eq!(row.records, 1);
        assert_eq!(
            row.revealed,
            json!({}),
            "a report without IDs revealed a value"
        );
        assert_eq!(row.choices["order"], json!("pseudonymise"));
        assert!(row.raw_copy_hold_until.is_none());

        let mut late = after_preview(&sc, &me, visit, &[("order", "include")]).await;
        late.visit.records.clear();
        let filed = app_reports::file(&sc.w.s, late, &me).await.unwrap();
        let row = sc.row(&filed).await;
        assert_eq!(row.records, 1, "a record that the reporter saw was dropped");
        assert_eq!(row.revealed, json!({}));
    }

    /// Review T-5, PV-4: free text may hold a name that no pattern finds, so the report page
    /// lists it with its stored text; a server's text is named but never shown to a visitor.
    #[tokio::test]
    async fn free_text_counts_as_personal() {
        let sc = scene(0).await;
        let me = sc.member().await;
        let text = "Could not save hours for Mari Tamm";
        sc.log(&me.subject, Uuid::now_v7(), LogBody::Text(text.into()))
            .await;
        let trace = "0af7651916cd43dd8448eb211c80319c";
        let server = t::StoredLog {
            source: sc.id,
            time: crate::now(),
            severity: Severity::Error,
            template: Some("server text about Jaan".into()),
            text: Some("server text about Jaan".into()),
            fields: vec![],
            attributes: vec![t::StoredAttribute::text(t::LOG_TRACE_ID, trace)],
        };
        let batch = t::ClassifiedBatch {
            logs: vec![server],
            ..Default::default()
        };
        sc.w.s.telemetry.store().write(&sc.id, batch).await.unwrap();
        let mut visit = sc.visit("v_priv2", Uuid::now_v7(), vec![]);
        visit.traces = vec![trace.into()];
        let p = app_reports::preview(&sc.w.s, &visit, &me).await.unwrap();
        assert_eq!(p.records_without_personal_fields, 0);
        assert_eq!(p.records.len(), 2);
        for r in &p.records {
            assert_eq!(r.personal_fields[0].field, "text");
            assert!(r.personal_fields[0].value.is_none());
        }
        let shown = serde_json::to_string(&p).unwrap();
        assert!(shown.contains(text), "{shown}");
        assert!(!shown.contains("server text"), "{shown}");
    }

    /// Card PRIV-2: a looked-up value gives the stand-in of the person, however it is typed.
    #[tokio::test]
    async fn a_lookup_finds_the_person_in_any_form() {
        let sc = scene(0).await;
        let mut seen = Vec::new();
        for value in ["kati@example.com", "Kati@Example.COM", "kati%40example.com"] {
            let answer =
                sc.w.s
                    .telemetry
                    .pseudonym(&sc.w.s, &sc.w.o(), sc.id.app, "customer", value)
                    .await
                    .unwrap();
            seen.push(answer["id"].as_str().unwrap().to_owned());
        }
        assert!(seen[0].starts_with("p_"));
        assert!(seen.iter().all(|id| *id == seen[0]), "{seen:?}");
    }

    /// Kimi's last review of PRIV-2, finding 2: an address with every byte escaped is longer than
    /// any address. The record, the revealed value and a lookup still have the one stand-in.
    #[tokio::test]
    async fn a_long_encoded_address_has_one_stand_in_in_record_reveal_and_lookup() {
        let sc = scene(7).await;
        let me = sc.member().await;
        let address = format!("{}@{}.ee", "a".repeat(64), "b".repeat(132));
        let once: String = address.bytes().map(|b| format!("%{b:02X}")).collect();
        let twice = once.replace('%', "%25");
        assert!(once.len() > 512 && twice.len() <= 1000);
        let mut looked_up = Vec::new();
        for value in [&address, &once, &twice] {
            let answer =
                sc.w.s
                    .telemetry
                    .pseudonym(&sc.w.s, &sc.w.o(), sc.id.app, "customer", value)
                    .await
                    .unwrap();
            looked_up.push(answer["id"].as_str().unwrap().to_owned());
        }
        assert!(
            looked_up.iter().all(|id| *id == looked_up[0]),
            "{looked_up:?}"
        );
        let id = Uuid::now_v7();
        let records = sc.log(&me.subject, id, order_and_phone(&twice)).await;
        let visit = sc.visit("v_priv2", id, records);
        let filter = t::TelemetryFilter::app(sc.id.app);
        let store = sc.w.s.telemetry.store();
        let stored = store.read(sc.id.tenant, &filter).await.unwrap();
        let stored = serde_json::to_string(&stored.logs[0].fields[0]).unwrap();
        assert!(stored.contains(&looked_up[0]), "{stored}");
        let report = after_preview(&sc, &me, visit, &[("order", "include")]).await;
        let filed = app_reports::file(&sc.w.s, report, &me).await.unwrap();
        let shown = reports::project_revealed(&sc.row(&filed).await.revealed, false);
        assert_eq!(shown[0].values.len(), 1);
        assert_eq!(shown[0].values[0]["id"], looked_up[0].as_str());
    }

    /// Review T-5, PV-9: the stand-in of a value revealed from a preview report is the one in
    /// the preview's own record, never the live one of the same person.
    #[tokio::test]
    async fn a_preview_report_never_shows_the_live_stand_in() {
        let mut sc = scene(7).await;
        let me = sc.member().await;
        let mut seen = Vec::new();
        for environment in [Environment::Live, Environment::Preview] {
            sc.id.environment = environment;
            let id = Uuid::now_v7();
            let records = sc
                .log(&me.subject, id, order_and_phone("Kati@Example.com"))
                .await;
            let mut visit = sc.visit("v_priv2", id, records);
            visit.environment = match environment {
                Environment::Live => AppEnv::Live,
                Environment::Preview => AppEnv::Preview,
            };
            let filter = t::TelemetryFilter {
                environment: Some(environment),
                ..t::TelemetryFilter::app(sc.id.app)
            };
            let stored =
                sc.w.s
                    .telemetry
                    .store()
                    .read(sc.id.tenant, &filter)
                    .await
                    .unwrap();
            let stored = serde_json::to_value(&stored.logs[0].fields[0]).unwrap();
            let report = after_preview(&sc, &me, visit, &[("order", "include")]).await;
            let filed = app_reports::file(&sc.w.s, report, &me).await.unwrap();
            let row = sc.row(&filed).await;
            let shown = reports::project_revealed(&row.revealed, false);
            assert_eq!(shown[0].values.len(), 1);
            let shown = shown[0].values[0]["id"].as_str().unwrap().to_owned();
            assert!(
                stored.to_string().contains(&shown),
                "{environment:?}: {shown} is not in {stored}"
            );
            seen.push(shown);
        }
        assert_ne!(
            seen[0], seen[1],
            "the preview report shows the live stand-in"
        );
    }

    #[tokio::test]
    async fn without_a_raw_copy_include_is_pseudonymise_and_a_stranger_gets_a_receipt() {
        let sc = scene(0).await;
        let anon = "anonymous:abcdefghijklmnopqrstuv";
        // An anonymous visit keeps no raw copy, whatever the gateway sends.
        assert!(
            sc.browse(anon, "v_anon", Some(Uuid::now_v7()), "anon-value")
                .await
                .is_empty()
        );
        let reporter = Reporter {
            subject: anon.into(),
            user: None,
        };
        let visit = sc.visit("v_anon", Uuid::now_v7(), vec![]);
        let p = app_reports::preview(&sc.w.s, &visit, &reporter)
            .await
            .unwrap();
        assert!(!p.raw_copy);
        assert_eq!(p.records.len(), 1);
        assert!(p.records[0].personal_fields[0].value.is_none());
        let filed = app_reports::file(&sc.w.s, sc.report(visit, &[("*", "include")]), &reporter)
            .await
            .unwrap();
        assert!(
            filed.issue_id.is_none(),
            "a stranger does not see the issue id"
        );
        let token = filed.receipt_token.expect("a receipt token, once");
        assert!(token.starts_with(reports::RECEIPT_TOKEN_PREFIX));
        let (tenant, issue) =
            sc.w.s
                .issues
                .store()
                .lookup_receipt(&crate::identity::secret::sha256(&token), crate::now())
                .await
                .unwrap()
                .expect("the token resolves its report");
        let row =
            sc.w.s
                .issues
                .store()
                .report_full(tenant, issue)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(row.choices, json!({ "order": "pseudonymise" }));
        assert_eq!(row.revealed, json!({}));
        assert!(row.raw_copy_hold_until.is_none());
        assert!(!row.reporter_member);
    }

    /// Review of G-4, finding 4: whether a reporter gets the issue id (and no receipt token)
    /// depends on `view` on the app's issues, not on a tenant role. A guest with a share of
    /// the app only gets a receipt token; a guest with `view` on the folder sees the issue.
    #[tokio::test]
    async fn only_a_reporter_who_sees_the_issue_gets_its_id() {
        let sc = scene(0).await;
        // A guest of the tenant with a share of the app only (not of its folder).
        let guest =
            sc.w.s
                .identity
                .upsert_from_login(&login("app-guest"))
                .await
                .unwrap();
        let (_, token) =
            sc.w.s
                .tenants
                .invite(&sc.w.o(), guest.email.clone(), MemberRole::Guest, None)
                .await
                .unwrap();
        sc.w.s
            .tenants
            .accept_invitation(&Actor::user(guest.id), &token)
            .await
            .unwrap();
        sc.w.s
            .sharing
            .add_grant(
                &sc.w.o(),
                sc.id.app,
                Grantee::User { id: guest.id },
                Role::View,
            )
            .await
            .unwrap();
        for (user, sees) in [(guest.id, false), (sc.w.viewer, true), (sc.w.member, true)] {
            let reporter = Reporter {
                subject: sc.subject(user).await,
                user: Some(user),
            };
            let visit = sc.visit("v_guest", Uuid::now_v7(), vec![]);
            let filed = app_reports::file(&sc.w.s, sc.report(visit, &[]), &reporter)
                .await
                .unwrap();
            assert_eq!(filed.issue_id.is_some(), sees, "{user:?}");
            assert_eq!(filed.receipt_token.is_none(), sees, "{user:?}");
        }
    }

    #[tokio::test]
    async fn bad_reports_are_refused() {
        let sc = scene(0).await;
        let reporter = Reporter {
            subject: "anonymous:abcdefghijklmnopqrstuv".into(),
            user: None,
        };
        let visit = sc.visit("v_x", Uuid::now_v7(), vec![]);
        let mut r = sc.report(visit.clone(), &[]);
        r.description = "  ".into();
        assert!(app_reports::file(&sc.w.s, r, &reporter).await.is_err());
        let mut r = sc.report(visit.clone(), &[]);
        r.error_reference = Some("not-a-ref".into());
        assert!(app_reports::file(&sc.w.s, r, &reporter).await.is_err());
        let r = sc.report(visit, &[("order", "show")]);
        assert!(app_reports::file(&sc.w.s, r, &reporter).await.is_err());
    }

    /// Reading a visit's records takes a place in the telemetry read budget and answers 503
    /// when the share of visit reads is full; the tenant's own reads go on.
    #[tokio::test]
    async fn visit_records_respects_telemetry_read_budget() {
        let sc = scene(0).await;
        let me = sc.member().await;
        let visit = sc.visit("v_budget", Uuid::now_v7(), vec![]);
        let cap = crate::telemetry::query::BudgetLimits::default().visit_concurrent;
        let mut permits = Vec::with_capacity(cap);
        for _ in 0..cap {
            permits.push(sc.w.s.telemetry.permit_visit(sc.id.tenant).unwrap());
        }
        let err = app_reports::preview(&sc.w.s, &visit, &me)
            .await
            .err()
            .unwrap();
        assert!(
            matches!(err, Error::Api(ref a) if a.code == ErrorCode::Unavailable),
            "expected 503 unavailable on preview, got {err:?}"
        );
        let err = app_reports::file(&sc.w.s, sc.report(visit.clone(), &[]), &me)
            .await
            .err()
            .unwrap();
        assert!(
            matches!(err, Error::Api(ref a) if a.code == ErrorCode::Unavailable),
            "expected 503 unavailable on file, got {err:?}"
        );
        let staff = ctx(sc.id.tenant, sc.w.owner);
        drop(sc.w.s.telemetry.permit(&staff).unwrap());
        permits.pop();
        let ok = app_reports::preview(&sc.w.s, &visit, &me).await.unwrap();
        assert_eq!(ok.records_without_personal_fields, 0);
        assert!(!ok.may_have_more);
        drop(permits);
    }

    /// A preview shows the newest `MAX_RECORDS` records and says that there can be more.
    #[tokio::test]
    async fn a_preview_says_when_it_does_not_show_all_records() {
        let sc = scene(0).await;
        let me = sc.member().await;
        let visit = sc.visit("v_long", Uuid::now_v7(), vec![]);
        let meta = t::BrowserMeta {
            app_host: None,
            browser: None,
            user: me.subject.clone(),
            visit: "v_long".into(),
        };
        let start = crate::now() - time::Duration::minutes(1);
        for (n, more) in [(app_reports::MAX_RECORDS, false), (1, true)] {
            for part in (0..n).collect::<Vec<_>>().chunks(50) {
                let logs = part.iter().map(|i| t::BrowserLogInput {
                    record: LogRecord {
                        time: start + time::Duration::milliseconds(*i as i64),
                        severity: Severity::Info,
                        body: LogBody::Template {
                            template: "clicked save".into(),
                            fields: vec![],
                        },
                        attributes: vec![],
                    },
                    kind: "console_error".into(),
                    route: None,
                    trace_id: None,
                });
                let batch = t::BrowserBatchInput {
                    logs: logs.collect(),
                    ..Default::default()
                };
                let (s, none) = (&sc.w.s, Arc::new(vec![]));
                s.telemetry
                    .ingest_browser_visit(s, &sc.proof, &sc.id, &meta, batch, none, None)
                    .await
                    .unwrap();
            }
            let p = app_reports::preview(&sc.w.s, &visit, &me).await.unwrap();
            assert_eq!(p.records.len(), 0);
            assert_eq!(
                p.records_without_personal_fields,
                app_reports::MAX_RECORDS as u64
            );
            assert_eq!(p.may_have_more, more);
        }
    }

    /// The gateway keeps the newest 64 traces of a visit: with so many, there can be records of
    /// older traces that the preview does not have.
    #[tokio::test]
    async fn a_preview_says_when_the_visit_can_have_more_traces() {
        let sc = scene(0).await;
        let me = sc.member().await;
        let mut visit = sc.visit("v_traces", Uuid::now_v7(), vec![]);
        for (n, more) in [
            (app_reports::MAX_TRACES - 1, false),
            (app_reports::MAX_TRACES, true),
        ] {
            visit.traces = (1..=n).map(|i| format!("{i:032x}")).collect();
            let p = app_reports::preview(&sc.w.s, &visit, &me).await.unwrap();
            assert_eq!(p.may_have_more, more, "{n} traces");
        }
    }

    /// Raw copies are matched to their log records by record ID, never by timestamp:
    /// two browser events sharing the exact same millisecond never swap or borrow each other's
    /// raw copies, and the record ID never appears in the preview answer.
    #[tokio::test]
    async fn raw_copy_is_matched_by_record_id_on_equal_timestamps() {
        let sc = scene(7).await;
        let me = sc.member().await;
        let vid = Uuid::now_v7();
        let ts = crate::now();
        let meta = t::BrowserMeta {
            app_host: None,
            browser: None,
            user: me.subject.clone(),
            visit: "v_same_ms".into(),
        };
        let visit_ctx = Visit::new(sc.id, &me.subject, vid).unwrap();
        // Two browser events at the exact same timestamp `ts`:
        // Event 1 has no personal fields; Event 2 has personal field `customer`.
        let batch_1 = t::BrowserBatchInput {
            logs: vec![
                t::BrowserLogInput {
                    record: LogRecord {
                        time: ts,
                        severity: Severity::Info,
                        body: LogBody::Template {
                            template: "clicked save".into(),
                            fields: vec![],
                        },
                        attributes: vec![],
                    },
                    kind: "console_error".into(),
                    route: None,
                    trace_id: None,
                },
                t::BrowserLogInput {
                    record: LogRecord {
                        time: ts,
                        severity: Severity::Error,
                        body: LogBody::Template {
                            template: "Cannot save {customer}".into(),
                            fields: vec![Attribute::new("customer", "Alice")],
                        },
                        attributes: vec![],
                    },
                    kind: "error".into(),
                    route: Some("/orders".into()),
                    trace_id: None,
                },
            ],
            ..Default::default()
        };
        let ids_1 =
            sc.w.s
                .telemetry
                .ingest_browser_visit(
                    &sc.w.s,
                    &sc.proof,
                    &sc.id,
                    &meta,
                    batch_1,
                    Arc::new(vec![]),
                    Some(&visit_ctx),
                )
                .await
                .unwrap()
                .1;
        assert_eq!(ids_1.len(), 1, "only Event 2 has a personal field");
        let visit = sc.visit("v_same_ms", vid, ids_1.clone());
        let p = app_reports::preview(&sc.w.s, &visit, &me).await.unwrap();
        assert_eq!(p.records_without_personal_fields, 1);
        assert_eq!(p.records.len(), 1);
        assert_eq!(
            p.records[0].template.as_deref(),
            Some("Cannot save {customer}")
        );
        assert_eq!(p.records[0].personal_fields[0].field, "customer");
        assert_eq!(
            p.records[0].personal_fields[0].value.as_deref(),
            Some("Alice")
        );
        let serialized = serde_json::to_string(&p).unwrap();
        assert!(
            !serialized.contains(&ids_1[0].id.to_string()),
            "raw record ID must never leave the core: {serialized}"
        );
        assert!(!serialized.contains("ruum.raw_record"), "{serialized}");
        assert!(!serialized.contains("ruum.raw_copy"), "{serialized}");

        // Two browser events at the exact same timestamp `ts2`, both with personal fields, with
        // their gateway locators passed in reversed order: neither swaps values and filing keeps
        // both raw copies.
        let ts2 = ts + time::Duration::seconds(1);
        let vid2 = Uuid::now_v7();
        let meta2 = t::BrowserMeta {
            app_host: None,
            browser: None,
            user: me.subject.clone(),
            visit: "v_two_same_ms".into(),
        };
        let visit_ctx2 = Visit::new(sc.id, &me.subject, vid2).unwrap();
        let batch_2 = t::BrowserBatchInput {
            logs: vec![
                t::BrowserLogInput {
                    record: LogRecord {
                        time: ts2,
                        severity: Severity::Error,
                        body: LogBody::Template {
                            template: "First {first_name}".into(),
                            fields: vec![Attribute::new("first_name", "Kati")],
                        },
                        attributes: vec![],
                    },
                    kind: "error".into(),
                    route: Some("/orders".into()),
                    trace_id: None,
                },
                t::BrowserLogInput {
                    record: LogRecord {
                        time: ts2,
                        severity: Severity::Error,
                        body: LogBody::Template {
                            template: "Second {email}".into(),
                            fields: vec![Attribute::new("email", "kati@example.test")],
                        },
                        attributes: vec![],
                    },
                    kind: "error".into(),
                    route: Some("/orders".into()),
                    trace_id: None,
                },
            ],
            ..Default::default()
        };
        let mut ids_2 =
            sc.w.s
                .telemetry
                .ingest_browser_visit(
                    &sc.w.s,
                    &sc.proof,
                    &sc.id,
                    &meta2,
                    batch_2,
                    Arc::new(vec![]),
                    Some(&visit_ctx2),
                )
                .await
                .unwrap()
                .1;
        assert_eq!(ids_2.len(), 2);
        ids_2.reverse();
        let visit2 = sc.visit("v_two_same_ms", vid2, ids_2);
        let p2 = app_reports::preview(&sc.w.s, &visit2, &me).await.unwrap();
        assert_eq!(p2.records.len(), 2);
        let first = p2
            .records
            .iter()
            .find(|r| r.template.as_deref() == Some("First {first_name}"))
            .expect("first record");
        let second = p2
            .records
            .iter()
            .find(|r| r.template.as_deref() == Some("Second {email}"))
            .expect("second record");
        assert_eq!(first.personal_fields[0].value.as_deref(), Some("Kati"));
        assert_eq!(
            second.personal_fields[0].value.as_deref(),
            Some("kati@example.test")
        );
        let mut report = sc.report(visit2, &[("*", "include")]);
        report.records = Some(p2.records.iter().filter_map(|r| r.id.clone()).collect());
        let filed = app_reports::file(&sc.w.s, report, &me).await.unwrap();
        let revealed = sc.row(&filed).await.revealed.to_string();
        assert!(revealed.contains("Kati"), "{revealed}");
        assert!(revealed.contains("kati@example.test"), "{revealed}");
    }
}

/// Writes `manifest` straight into the store as the head of `id`, as another release would.
async fn write_raw_manifest(w: &World, id: NodeId, manifest: Value) {
    let (_, head) =
        w.s.issues
            .store()
            .content(w.team.id, id)
            .await
            .unwrap()
            .unwrap();
    let content = IssueContent::from_manifest(&manifest).expect("this release reads it");
    let row = store::IssueRow::new(w.team.id, id, &content, crate::now());
    w.s.issues
        .store()
        .write_version(
            &w.m(),
            store::VersionWrite {
                node: id,
                manifest,
                row,
                expected_head: Some(head),
                if_revision: None,
                status_change: None,
                report_hold: None,
            },
        )
        .await
        .unwrap();
}

/// Backlog T-239 (card REPORT-4; design 12.7, expand then contract): an issue written by the
/// release after (with `links.error_reference` and a `links` key this release does not know) is
/// rewritten by this release, the release before of the next one (a status change during a
/// rolling deploy or after a rollback, a title change, a mute): every link stays as it was.
#[tokio::test]
async fn the_release_before_keeps_the_links_of_the_release_after() {
    let w = world().await;
    let i = w.file(&w.m(), w.req("later links")).await.unwrap();
    let id = i.node.id;
    let (manifest, _) =
        w.s.issues
            .store()
            .content(w.team.id, id)
            .await
            .unwrap()
            .unwrap();
    let mut later = manifest.clone();
    let later_links = json!({
        "error_reference": "7K3QX9M2AB",
        "evidence_id": "0190f0e2-7c1d-7a00-8000-000000000001",
        "seen_in": ["web", "ios"],
        "triage": { "score": 3 },
    });
    later["links"] = later_links.clone();
    write_raw_manifest(&w, id, later).await;

    // The answer shows them too: the contract's `links` allows more keys.
    let read = w.s.issues.get(&w.s, &w.m(), id).await.unwrap();
    assert_eq!(
        read.content.links.error_reference.as_deref(),
        Some("7K3QX9M2AB")
    );
    assert_eq!(
        serde_json::to_value(&read.content.links).unwrap(),
        later_links
    );

    for change in [
        json!({ "status": "closed" }),
        json!({ "status": "open", "title": "later links, renamed" }),
        json!({ "muted": true }),
    ] {
        w.update(&w.m(), id, change).await.unwrap();
        let (stored, _) =
            w.s.issues
                .store()
                .content(w.team.id, id)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(stored["links"], later_links, "a rewrite dropped a link");
    }
    let (stored, _) =
        w.s.issues
            .store()
            .content(w.team.id, id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(stored["title"], json!("later links, renamed"));
    assert_eq!(stored["status"], json!("open"));
}

/// Backlog T-239: keys of a later release are kept, but only in a bounded form; the keys this
/// release knows are still checked against its schema.
#[test]
fn later_links_are_bounded_and_known_links_still_checked() {
    let base = json!({
        "title": "t",
        "status": "open",
        "source": "person",
        "template_ref": { "template_id": "gallery:bug", "version": "1.0.0" },
        "fields": {},
        "body": "",
        "assignee": null,
        "links": {},
        "muted_until": null,
    });
    let with = |links: Value| {
        let mut m = base.clone();
        m["links"] = links;
        m
    };
    check_schema(&base).unwrap();
    check_schema(&with(
        json!({ "error_reference": "7K3QX9M2AB", "next_link": "x" }),
    ))
    .unwrap();
    // The known keys keep their rules next to later ones.
    assert_eq!(
        code(check_schema(&with(
            json!({ "error_reference": "bad", "next_link": "x" })
        ))),
        ErrorCode::ValidationFailed
    );
    assert_eq!(
        code(check_schema(&with(
            json!({ "fingerprint": 7, "next_link": "x" })
        ))),
        ErrorCode::ValidationFailed
    );
    // Not snake_case.
    for k in ["Next", "next-link", "1st", "", "näme", &"k".repeat(65)] {
        let mut l = Map::new();
        l.insert(k.to_string(), json!("x"));
        assert_eq!(
            code(check_schema(&with(Value::Object(l)))),
            ErrorCode::ValidationFailed,
            "key {k:?}"
        );
    }
    // At most MAX_LATER_LINKS keys.
    let many = |n: usize| {
        Value::Object(
            (0..n)
                .map(|i| (format!("later_{i}"), json!(i)))
                .collect::<Map<_, _>>(),
        )
    };
    check_schema(&with(many(MAX_LATER_LINKS))).unwrap();
    assert_eq!(
        code(check_schema(&with(many(MAX_LATER_LINKS + 1)))),
        ErrorCode::ValidationFailed
    );
    // At most MAX_LATER_LINKS_BYTES in all.
    check_schema(&with(
        json!({ "big": "x".repeat(MAX_LATER_LINKS_BYTES - 10) }),
    ))
    .unwrap();
    assert_eq!(
        code(check_schema(&with(
            json!({ "big": "x".repeat(MAX_LATER_LINKS_BYTES) })
        ))),
        ErrorCode::ValidationFailed
    );
    // A content of this release has no later keys and writes none.
    let c = IssueContent::from_manifest(&with(json!({ "app_id": Uuid::now_v7() }))).unwrap();
    assert!(c.links.later.is_empty());
    assert!(c.to_manifest().unwrap()["links"].get("later").is_none());
}

/// Review T-5, PV-4 (Kimi, rounds 2 and 3): a report with a removed field never places a hold on
/// the shared key: not when it is filed, not in a sweep, not after a reopen. The time that it
/// shows follows the app's own retention. Without a removed field the hold is as before.
#[tokio::test]
async fn a_report_with_a_removed_field_places_no_hold() {
    let w = world().await;
    let raw = Arc::new(MemoryRawCopy::new());
    w.s.issues.set_raw_copy(raw.clone());
    let app = w.app().await;
    let store = w.s.apps.store();
    let row = store.get_app(w.team.id, app).await.unwrap().unwrap();
    let mut settings = row.settings.clone();
    settings.raw_copy_days = 7;
    store
        .update_settings(&w.o(), app, &row.settings, &settings, json!({}))
        .await
        .unwrap()
        .unwrap();
    for removes in [false, true] {
        let visit = Uuid::now_v7().simple().to_string();
        let mut report = t231_report(&w, &visit, "abcdefghijklmnopqrstuv");
        report.reporter_member = true;
        report.hold_raw_copy = true;
        report.raw_records = vec![crate::telemetry::raw_copy::RecordId {
            id: Uuid::now_v7(),
            time: crate::now(),
            trace_id: None,
            available_fields: vec!["fields[0].customer".into()],
        }];
        if removes {
            report.choices.insert("phone".into(), FieldChoice::Remove);
        }
        let filed =
            w.s.issues
                .file_report(&w.s, w.team.id, app, report)
                .await
                .unwrap();
        let issue = filed.issue.value.node.id;
        let held = || raw.hold_until(w.team.id, issue).is_some();
        assert_eq!(held(), !removes, "filed");
        w.s.issues.sweep_reports(&w.s, crate::now()).await.unwrap();
        assert_eq!(held(), !removes, "swept");
        for status in ["closed", "open"] {
            w.update(&w.m(), issue, json!({ "status": status }))
                .await
                .unwrap();
        }
        assert_eq!(held(), !removes, "reopened");
        let row =
            w.s.issues
                .store()
                .report_full(w.team.id, issue)
                .await
                .unwrap()
                .unwrap();
        let shown = row.raw_copy_hold_until.expect("the copy is there") - row.created_at;
        assert_eq!(shown <= time::Duration::days(7), removes, "{shown}");
    }
}

/// Review of REPORT-4: the shipped `issue.schema.json` itself (not only `check_schema`, which
/// strips later keys first) accepts a stored manifest with later `links` keys, so a reader that
/// validates against the contract agrees with this release; a key that is not snake_case is
/// still refused by the contract.
#[test]
fn the_issue_contract_accepts_later_links() {
    let with = |links: Value| {
        json!({
            "title": "t",
            "status": "open",
            "source": "report",
            "template_ref": { "template_id": "gallery:bug", "version": "1.0.0" },
            "links": links,
        })
    };
    let good =
        with(json!({ "error_reference": "7K3QX9M2AB", "next_link": "x", "later_2": {"a": 1} }));
    check_schema(&good).unwrap();
    assert!(schema_validator().is_valid(&good));
    for k in ["Next", "next-link", "1st", &"k".repeat(65)] {
        let mut l = Map::new();
        l.insert(k.to_string(), json!("x"));
        assert!(
            !schema_validator().is_valid(&with(Value::Object(l))),
            "key {k:?}"
        );
    }
    // The known keys keep their rules in the contract too.
    assert!(!schema_validator().is_valid(&with(json!({ "fingerprint": 7, "next_link": "x" }))));
}

/// A report of `reporter` on `visit_id` that includes the field `customer` and holds the raw copy.
fn t231_report(w: &World, visit_id: &str, reporter: &str) -> FileReport {
    let mut fields = Map::new();
    fields.insert("steps".into(), json!("Click buy"));
    fields.insert("actual".into(), json!("Error 500"));
    let mut choices = std::collections::BTreeMap::new();
    choices.insert("customer".into(), FieldChoice::Include);
    FileReport {
        parent_id: w.folder,
        template_id: "gallery:issue-bug".into(),
        title: "Atomic report".into(),
        fields,
        body: String::new(),
        fingerprint: None,
        deployment_id: None,
        visit_id: visit_id.into(),
        reporter: reporter.into(),
        reporter_member: false,
        reporter_email: Some("buyer@example.test".into()),
        choices,
        context: json!({ "route": "/buy" }),
        screenshot_node_id: None,
        records: 1,
        raw_records: vec![crate::telemetry::raw_copy::RecordId {
            id: uuid::Uuid::now_v7(),
            time: crate::now(),
            trace_id: None,
            available_fields: vec!["customer".into()],
        }],
        hold_raw_copy: true,
        error_reference: None,
    }
}

/// The names of the nodes in the world's folder.
async fn folder_names(w: &World) -> Vec<String> {
    w.s.nodes
        .list_children(
            &w.o(),
            w.folder,
            crate::nodes::ChildOrder::Name,
            PageRequest::default(),
        )
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|n| n.name)
        .collect()
}

/// Backlog T-231 (card REPORT-4): a database failure after the issue insert leaves no issue
/// without its report and no hold: the issue node goes again (as the app, through the trash and
/// the purge) and the hold is released; the same report sent again is filed once.
#[tokio::test]
async fn a_report_whose_row_fails_leaves_no_issue_and_no_hold() {
    let w = world().await;
    let raw = Arc::new(MemoryRawCopy::new());
    w.s.issues.set_raw_copy(raw.clone());
    let app = w.app().await;
    let visit = "0123456789abcdef0123456789abcdef";
    let reporter = "Reporter_231231-abcdef";
    raw.insert(
        w.team.id,
        Some(app),
        visit,
        reporter,
        "customer",
        RevealedEntry {
            value: json!("buyer-231@example.test"),
            pseudonym: crate::privacy::Pseudonym::parse("p_aabbccddeeff").unwrap(),
        },
    );
    let before = folder_names(&w).await;

    w.s.issues
        .fail_report_rows
        .store(true, std::sync::atomic::Ordering::SeqCst);
    // A tree that is busy with other changes ends no clean-up (TREE-1; integration of run 45).
    crate::nodes::rules::BUSY.set(2);
    let err =
        w.s.issues
            .file_report(&w.s, w.team.id, app, t231_report(&w, visit, reporter))
            .await
            .unwrap_err();
    assert!(matches!(err, Error::Internal(_)), "{err:?}");
    assert_eq!(crate::nodes::rules::BUSY.get(), 0, "the seam ran");
    assert_eq!(
        folder_names(&w).await,
        before,
        "an issue stayed without its report"
    );
    assert_eq!(
        raw.active_holds(w.team.id),
        0,
        "a hold stayed without its report"
    );
    // The issue was made and removed again, in the journal, with the app as actor.
    let entries = w.s.journal.read(&w.o(), None, 1000).await.unwrap().items;
    let gone: Vec<_> = entries
        .iter()
        .filter(|e| {
            e.actor.actor.kind == PrincipalKind::App
                && matches!(
                    e.event,
                    crate::journal::EventType::NodeTrashed | crate::journal::EventType::NodePurged
                )
        })
        .collect();
    assert_eq!(gone.len(), 2, "{entries:?}");

    // The same report again, with the row working: one issue, with its report and its hold.
    w.s.issues
        .fail_report_rows
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let filed =
        w.s.issues
            .file_report(&w.s, w.team.id, app, t231_report(&w, visit, reporter))
            .await
            .unwrap();
    let id = filed.issue.value.node.id;
    assert_eq!(
        folder_names(&w)
            .await
            .iter()
            .filter(|n| n.starts_with("Atomic report"))
            .count(),
        1
    );
    assert!(raw.hold_until(w.team.id, id).is_some());
    assert_eq!(raw.active_holds(w.team.id), 1);
    let rep =
        w.s.issues
            .get(&w.s, &w.m(), id)
            .await
            .unwrap()
            .report
            .unwrap();
    assert_eq!(rep.revealed.len(), 1);
}

/// Backlog T-231: a failure before the issue (the raw-copy store) writes no issue either.
#[tokio::test]
async fn a_report_whose_hold_fails_writes_no_issue() {
    let w = world().await;
    let raw = Arc::new(MemoryRawCopy::new());
    w.s.issues.set_raw_copy(raw.clone());
    let app = w.app().await;
    let before = folder_names(&w).await;
    raw.fail_holds(true);
    let r =
        w.s.issues
            .file_report(
                &w.s,
                w.team.id,
                app,
                t231_report(
                    &w,
                    "0123456789abcdef0123456789abcde2",
                    "Reporter_231232-abcdef",
                ),
            )
            .await;
    assert!(r.is_err());
    assert_eq!(folder_names(&w).await, before);
}

/// Backlog T-231 (G-4, Kimi draft 4): the raw copy erased between `exists` and `reveal` files the
/// report without the values and without a hold, never half filed.
#[tokio::test]
async fn a_raw_copy_erased_between_exists_and_reveal_files_without_values() {
    let w = world().await;
    let raw = Arc::new(MemoryRawCopy::new());
    w.s.issues.set_raw_copy(raw.clone());
    let app = w.app().await;
    let visit = "0123456789abcdef0123456789abcde3";
    let reporter = "Reporter_231233-abcdef";
    raw.insert(
        w.team.id,
        Some(app),
        visit,
        reporter,
        "customer",
        RevealedEntry {
            value: json!("erased-231@example.test"),
            pseudonym: crate::privacy::Pseudonym::parse("p_aabbccddeeff").unwrap(),
        },
    );
    raw.erase_after_exists(w.team.id, visit, reporter);
    let filed =
        w.s.issues
            .file_report(&w.s, w.team.id, app, t231_report(&w, visit, reporter))
            .await
            .unwrap();
    let id = filed.issue.value.node.id;
    let rep =
        w.s.issues
            .get(&w.s, &w.m(), id)
            .await
            .unwrap()
            .report
            .unwrap();
    assert!(
        rep.revealed.is_empty(),
        "values of an erased raw copy were stored"
    );
    let receipt =
        w.s.issues
            .resolve_receipt(filed.receipt_token.as_deref().unwrap())
            .await
            .unwrap();
    assert!(
        receipt.raw_copy_until.is_none(),
        "a hold was shown on an erased copy"
    );
    let full =
        w.s.issues
            .store()
            .report_full(w.team.id, id)
            .await
            .unwrap()
            .unwrap();
    assert!(full.raw_copy_hold_until.is_none());
    // The erasure won: the copy is gone for later reads too.
    assert_eq!(
        code(
            w.s.issues
                .raw_copy(&w.s)
                .reveal(
                    &reports::report_raw_copy(w.team.id, Some(app), &full).unwrap(),
                    &["customer".to_string()]
                )
                .await
        ),
        ErrorCode::Conflict
    );
}

/// Backlog T-231 (Kimi review of REPORT-4, finding 1): a filing that stopped between the issue and
/// its report row (a crash, an outage that its own undoing could not reach) leaves a `report`
/// issue without its row. The report sweep removes it once it is older than a filing takes; it
/// leaves a younger one, one with its row, and one that a person changed meanwhile.
#[tokio::test]
async fn the_report_sweep_removes_unfinished_report_issues() {
    let w = world().await;
    w.s.issues.set_raw_copy(Arc::new(MemoryRawCopy::new()));
    let app = w.app().await;
    let lone = w.report_issue(app).await.node.id;
    let touched = w.report_issue(app).await.node.id;
    w.update(&w.m(), touched, json!({ "status": "in_progress" }))
        .await
        .unwrap();
    let filed =
        w.s.issues
            .file_report(
                &w.s,
                w.team.id,
                app,
                t231_report(
                    &w,
                    "0123456789abcdef0123456789abcde4",
                    "Reporter_231234-abcdef",
                ),
            )
            .await
            .unwrap()
            .issue
            .value
            .node
            .id;
    // Young: nothing yet.
    let now = crate::now();
    let s0 = w.s.issues.sweep_reports(&w.s, now).await.unwrap();
    assert_eq!(s0.unfinished_removed, 0);
    assert!(w.s.nodes.get(&w.o(), lone).await.is_ok());
    // Older than a filing takes: the unfinished one goes, as the app, through the trash.
    let later = now + reports::UNFINISHED_REPORT_AGE + time::Duration::minutes(1);
    let s1 = w.s.issues.sweep_reports(&w.s, later).await.unwrap();
    assert_eq!(s1.unfinished_removed, 1);
    assert_eq!(code(w.s.nodes.get(&w.o(), lone).await), ErrorCode::NotFound);
    assert!(w.s.nodes.get(&w.o(), touched).await.is_ok());
    assert!(
        w.s.issues
            .get(&w.s, &w.m(), filed)
            .await
            .unwrap()
            .report
            .is_some()
    );
    // Again: nothing more to do (the changed one stays, quietly).
    let s2 = w.s.issues.sweep_reports(&w.s, later).await.unwrap();
    assert_eq!(s2.unfinished_removed, 0);
}

/// Card PRIV-1 (finding PV-5): the values that a reporter revealed, and asking for more, need
/// `edit` on the issue's app, as the masked error records do. Sharing the issue's folder, or moving
/// the issue to a folder with other editors, opens neither.
#[tokio::test]
async fn revealed_values_and_reveal_requests_need_edit_on_the_app() {
    let w = world().await;
    let raw = Arc::new(MemoryRawCopy::new());
    w.s.issues.set_raw_copy(raw.clone());
    let app = w.app().await;
    let token = crate::identity::secret::random_secret(reports::RECEIPT_TOKEN_PREFIX);
    let now = crate::now();
    let (issue, visit_id, reporter) = seed_report(
        &w,
        app,
        &token,
        None,
        Some(now + reports::MAX_RAW_COPY_HOLD),
        Some(now + reports::DEFAULT_RECEIPT_LIFETIME),
        now,
    )
    .await;
    let id = issue.node.id;
    raw.insert(
        w.team.id,
        Some(app),
        &visit_id,
        &reporter,
        "customer",
        RevealedEntry {
            value: json!("kati@example.test"),
            pseudonym: crate::privacy::Pseudonym::parse("p_112233445566").unwrap(),
        },
    );
    w.s.issues
        .decide_reveal(
            &w.s,
            DecideIssueReveal {
                token,
                request_id: None,
                fields: vec![FieldDecision {
                    field: "customer".into(),
                    choice: RevealChoice::Allow,
                }],
            },
        )
        .await
        .unwrap();

    // The issue goes to a folder that an outside tester may edit; the app stays where it is.
    let issues =
        w.s.nodes
            .create(
                &w.o(),
                NewNode {
                    parent_id: w.team.root_node_id,
                    name: "Issues".into(),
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
    w.s.sharing
        .add_grant(
            &w.o(),
            issues,
            Grantee::User { id: w.commenter },
            Role::Edit,
        )
        .await
        .unwrap();
    w.s.nodes
        .move_node(
            &w.o(),
            id,
            crate::nodes::MoveRequest {
                parent_id: issues,
                name: None,
                on_conflict: OnConflict::Fail,
                if_revision: None,
            },
        )
        .await
        .unwrap();

    let ask = |c: Context| {
        let w = &w;
        async move {
            w.s.issues
                .create_reveal_request(
                    &w.s,
                    &c,
                    id,
                    CreateRevealRequest {
                        fields: vec!["phone".into()],
                        reason: "which phone".into(),
                    },
                )
                .await
        }
    };
    // The tester has `edit` on the issue and only `comment` on the app: the report without values.
    let tester = w.c();
    let agent = w.agent(w.commenter, Role::Manage).await;
    for c in [&tester, &agent] {
        let read = w.s.issues.get(&w.s, c, id).await.unwrap();
        let report = read.report.expect("the rest of the report needs edit here");
        assert!(report.revealed.is_empty(), "{:?}", report.revealed);
        assert_eq!(report.records, 2);
        let all = ListIssues::default();
        let listed = w.s.issues.list(&w.s, c, all).await.unwrap();
        let mine = listed.items.iter().find(|i| i.node.id == id).unwrap();
        assert!(mine.report.as_ref().unwrap().revealed.is_empty());
    }
    let changed = w.update(&tester, id, json!({ "title": "Seen" })).await;
    assert!(changed.unwrap().report.unwrap().revealed.is_empty());
    assert_eq!(code(ask(tester.clone()).await), ErrorCode::PermissionDenied);

    // The member may edit both, also after the move; so may the tester with `edit` on the app.
    w.s.sharing
        .add_grant(&w.o(), app, Grantee::User { id: w.commenter }, Role::Edit)
        .await
        .unwrap();
    for c in [w.m(), tester.clone()] {
        let read = w.s.issues.get(&w.s, &c, id).await.unwrap();
        let revealed = read.report.unwrap().revealed;
        assert_eq!(revealed[0].values, vec![json!("kati@example.test")]);
    }
    ask(w.m()).await.unwrap();
    // The tester passes the check of the rights too; the open request asks for this field already.
    let again = ask(tester).await;
    assert_eq!(api_hint(again).as_deref(), Some(reveal::FIELD_ASKED_HINT));
}

/// Backlog T-185: the report sweep takes a non-blocking advisory lock so only one replica sweeps
/// at a time, and skips reports whose generation and hold state O-3b already has without extra
/// hold upserts or key-unwrapping `exists` checks.
#[tokio::test]
async fn report_sweep_skips_unchanged_holds_and_serializes_replicas() {
    let w = world().await;
    let app = w.app().await;
    let raw = Arc::new(MemoryRawCopy::new());
    w.s.issues.set_raw_copy(raw.clone());
    let now = crate::now();
    let token = crate::identity::secret::random_secret(reports::RECEIPT_TOKEN_PREFIX);
    let (issue, _, _) = seed_report(
        &w,
        app,
        &token,
        None,
        Some(now + reports::MAX_RAW_COPY_HOLD),
        Some(now + reports::DEFAULT_RECEIPT_LIFETIME),
        now,
    )
    .await;

    // First sweep syncs the hold.
    let s1 = w.s.issues.sweep_reports(&w.s, now).await.unwrap();
    assert_eq!(s1.holds_synced, 1);
    let holds_after_first = raw.hold_calls();
    let exists_after_first = raw.exists_calls();
    assert_eq!(holds_after_first, 1);
    assert_eq!(exists_after_first, 1);

    // Second sweep with no status or plan change skips both `hold` and `exists`.
    let s2 = w.s.issues.sweep_reports(&w.s, now).await.unwrap();
    assert_eq!(s2.holds_synced, 0);
    assert_eq!(raw.hold_calls(), holds_after_first);
    assert_eq!(raw.exists_calls(), exists_after_first);

    // While another replica holds the sweep lock, a concurrent sweep returns immediately without
    // touching O-3b even after the issue closes.
    raw.fail_holds(true);
    w.update(&w.m(), issue.node.id, json!({ "status": "closed" }))
        .await
        .unwrap();
    raw.fail_holds(false);
    let replica_lock =
        w.s.issues
            .store()
            .try_lock_report_sweep()
            .await
            .unwrap()
            .expect("first replica acquires the lock");
    let skipped = w.s.issues.sweep_reports(&w.s, now).await.unwrap();
    assert_eq!(skipped, ReportSweep::default());
    assert!(raw.hold_until(w.team.id, issue.node.id).is_some());

    // Once the first replica releases the lock, the next sweep syncs the close.
    drop(replica_lock);
    let s3 = w.s.issues.sweep_reports(&w.s, now).await.unwrap();
    assert_eq!(s3.holds_synced, 1);
    assert!(raw.hold_until(w.team.id, issue.node.id).is_none());
}

/// Card PROVSAFE: the state of an issue follows its hooks and its versions from any stored
/// generation, and a late report of a version never replaces the state of the trash or of a newer
/// version.
#[tokio::test]
async fn the_state_of_an_issue_does_not_depend_on_a_clock() {
    use crate::providers::ProviderState;
    use crate::providers::store::status;
    let w = world().await;
    let id = w.file(&w.m(), w.req("clocks")).await.unwrap().node.id;
    let typed = w.s.typed_nodes.clone();
    let row = async || typed.get(w.team.id, id).await.unwrap().unwrap();
    let first = row().await;
    assert_eq!((first.state, first.generation), (ProviderState::Ready, 1));
    let ahead = (crate::now().unix_timestamp() + 100_000_000) * 1_000_000;
    let other = status(id, ProviderState::Ready, ahead, first.observed_version);
    typed.report(w.team.id, &other).await.unwrap();

    w.update(&w.m(), id, json!({ "title": "Next" }))
        .await
        .unwrap();
    let next = row().await;
    assert_ne!(next.desired_version, first.desired_version);
    assert_eq!(next.observed_version, Some(next.desired_version));
    assert_eq!(next.generation, ahead + 1);

    let provider = w.s.issues.provider().clone();
    let report = async |v| provider.report_version(w.team.id, id, v).await.unwrap();
    report(first.desired_version).await;
    assert_eq!(row().await, next, "an older version says nothing");
    w.s.nodes.trash(&w.m(), id, None).await.unwrap();
    w.deliver().await;
    let trashed = row().await;
    assert_eq!(
        (trashed.state, trashed.reason.as_deref()),
        (ProviderState::Suspended, Some("trashed"))
    );
    report(next.desired_version).await;
    assert_eq!(row().await, trashed);
}

/// Card PROVSAFE: one open request per field, and a limit per person and per space.
#[tokio::test]
async fn a_field_is_asked_once_until_the_answer() {
    let w = world().await;
    let id = w.report_issue(w.app().await).await.node.id;
    let store = w.s.issues.store();
    store
        .insert_full_report(w.team.id, id, reveal_report())
        .await
        .unwrap();
    let people: Vec<UserId> = (0..REVEAL_PEOPLE).map(|_| UserId::new()).collect();
    reveal_rules(store.as_ref(), &w.m(), &people, id).await;
}

/// How many people [`reveal_rules`] needs: as many as bring the space to its limit, and one more.
pub(super) const REVEAL_PEOPLE: i64 =
    crate::mailing::REVEAL_REQUEST_PER_TENANT / crate::mailing::REVEAL_REQUEST_PER_USER + 2;

/// A report for [`reveal_rules`], with a pseudonymised field for each request.
pub(super) fn reveal_report() -> super::store::NewFullReport {
    let now = crate::now();
    let token = crate::identity::secret::random_secret(reports::RECEIPT_TOKEN_PREFIX);
    let choices: serde_json::Map<String, Value> = (0..=crate::mailing::REVEAL_REQUEST_PER_TENANT)
        .map(|i| (format!("f{i}"), json!("pseudonymise")))
        .collect();
    super::store::NewFullReport {
        visit_id: "0123456789abcdef0123456789abcdef".into(),
        reporter: "p_abcdef012345".into(),
        reporter_member: false,
        reporter_email: None,
        reporter_email_delete_at: None,
        choices: Value::Object(choices),
        context: json!({ "route": "/orders" }),
        report_title: "Order failed".into(),
        screenshot_node_id: None,
        records: 1,
        raw_records: json!([]),
        raw_copy_hold_until: Some(now + reports::MAX_RAW_COPY_HOLD),
        receipt_token_hash: Some(crate::identity::secret::sha256(&token)),
        receipt_expires_at: Some(now + reports::DEFAULT_RECEIPT_LIFETIME),
        revealed: json!({}),
        refused_fields: Vec::new(),
        created_at: now,
    }
}

/// The rules of `IssueStore::create_reveal_request` on [`reveal_report`], on both stores.
pub(super) async fn reveal_rules(
    store: &dyn IssueStore,
    ctx: &Context,
    people: &[UserId],
    issue: NodeId,
) {
    use crate::mailing::{REVEAL_REQUEST_PER_TENANT, REVEAL_REQUEST_PER_USER};
    let (member, other) = (people[0], *people.last().unwrap());
    let ask = async |fields: &[i64], by: UserId| {
        let row = RevealRequestRow {
            tenant_id: ctx.tenant,
            id: uuid::Uuid::now_v7(),
            issue_node_id: issue,
            fields: fields
                .iter()
                .map(|f| (format!("f{f}"), RevealFieldState::Pending))
                .collect(),
            reason: "which one".into(),
            requested_by: by,
            created_at: crate::now(),
            decided_at: None,
        };
        store.create_reveal_request(ctx, &row, None).await
    };
    let asked = |r: Result<bool>| api_hint(r).as_deref() == Some(reveal::FIELD_ASKED_HINT);
    ask(&[0], member).await.unwrap();
    assert!(asked(ask(&[0], member).await));
    assert!(asked(ask(&[0], other).await), "whoever asks");
    assert!(asked(ask(&[1, 0], member).await));
    // A refused request leaves nothing open and counts nothing.
    for made in 1..REVEAL_REQUEST_PER_USER {
        ask(&[made], member).await.unwrap();
    }
    let mut made = REVEAL_REQUEST_PER_USER;
    assert_eq!(code(ask(&[made], member).await), ErrorCode::RateLimited);
    // The limit of the space: other people, and each of them within the own limit.
    for by in &people[1..] {
        for _ in 0..REVEAL_REQUEST_PER_USER.min(REVEAL_REQUEST_PER_TENANT - made) {
            ask(&[made], *by).await.unwrap();
            made += 1;
        }
    }
    assert_eq!(made, REVEAL_REQUEST_PER_TENANT);
    assert_eq!(code(ask(&[made], other).await), ErrorCode::RateLimited);
}
