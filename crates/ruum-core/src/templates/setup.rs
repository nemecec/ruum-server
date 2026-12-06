//! New project from a template (`docs/DESIGN.md` 2.7; `docs/STEP3.md` "Templates", card L-2):
//! `instantiateTemplate` and `getTemplateSetup`.
//!
//! # `instantiateTemplate` ([`instantiate`])
//!
//! The checks, in this order, before anything is written:
//!
//! 1. A share link: `403 user_required`.
//! 2. The template: a gallery slug for every signed-in principal (read through the
//!    [`super::TemplateSource`], never a node of any tenant), or a template folder of the
//!    caller's tenant with `view` (anything else, also a template of another tenant, is the
//!    same `404` as an unknown ID). It must be a `project` template (`422` for an issue
//!    template); a tenant folder with a broken `template.yaml` is `422` with the pointer.
//! 3. `edit` on `parent_id` (agents within their scope: the scope's subtree and `max_role`),
//!    which must be a live folder (`422`).
//! 4. Guests and agents of guests: the tenant policy `guests_create_resources` (`403
//!    permission_denied`, hint `guests_create_resources`), for every template.
//! 5. The body: the name rules of nodes, `version` (when given) equal to the template's
//!    version, every key of `placeholders` a placeholder of the template with at most 50
//!    grantees, and no grantees for an app role placeholder (`422`; an app role goes live with
//!    the first publish, so it stays open: provisional decision L2-D4).
//!
//! Then it writes the project folder `name` under the parent (`409` on a name clash), its
//! `project.yaml` with `template_ref` (the template ID and version) and the setup row, and
//! answers `202` with the setup. A failure after the folder exists moves it to the trash (or
//! renames it when the caller may not trash), so no half project stays without a setup.
//!
//! # The steps (a background task of the process)
//!
//! | Step `kind` | What it does |
//! |---|---|
//! | `file` (always first) | copies the template's files into the project: never `template.yaml`, never the folder `<base>/` of an app archive `<base>.tar.gz` (its files are in the archive; L2-D2), never the template's `project.yaml` (the setup writes its own), never a typed node, link, session, log, memory or `.agents` folder of a tenant template (so a database's data is never copied: L2-D3), and in an `issues` folder only `issue_template` files (never report attachments). A folder that a `folder` step declares gets that type when the copy makes it |
//! | `folder`, `smart_folder` | makes the folder `path` with its `type` (also the folders on the way), or keeps the copied one; with `from` other than `path`, copies the project's folder `from` there |
//! | `database` | `createDatabase` as the caller with the template's manifest, waits until it is `ready`, then runs the `.sql` files of `migrations` in name order and the sample data through D-2's migration run (see below) |
//! | `app` | `createApp` as the caller |
//! | `preview` | `createAppDeployment` as the caller (the deployer) from the project's copy of the archive (`source.kind: file`): every check of that operation applies (bindings, secrets, quota, plan); waits until the preview is `ready` or `failed` |
//! | `issue_template` | for each `issues` folder of the setup without an issue template after the copy: the gallery's `bug`, `feature` and `question` as files of type `issue_template` that name the template (`template_ref`; L2-D5) |
//! | `grants` (always last) | each named placeholder gets its grantees through `addGrant` as the caller (the normal grant rules: `share` on the node, the caller's role and scope), on `on` (default the project folder) |
//!
//! **Database migrations and sample data** (L2-D1). Each migration file of the new database
//! (`.sql` files of `migrations` in name order, at most [`MAX_MIGRATION_FILES`] and
//! [`MAX_MIGRATION_BYTES`] together, read one at a time) and then the sample data (as the
//! migration [`SAMPLE_DATA_MIGRATION`]) goes through
//! [`crate::databases::DatabaseService::apply_migration`] as the caller: every check of
//! `applyDatabaseMigration` applies (the right on a live database, the trash, the body and
//! statement rules, the class limits, the lock). An agent needs its user's `write_live` grant and
//! a person's approval, as on any live database: the step then waits (until the setup's
//! deadline) and its message says what it waits for (the grant prompt URL, or the approval). A
//! failed migration shows its SQLSTATE only, never the engine's text (the setup is read with
//! `view`). The database is made empty (`source` none), never as a copy of another database, so
//! no `full` data reaches it.
//!
//! Messages are written for every reader of the setup (`view`): a failed preview names its
//! stage, the stage's error code and the deployment, never the stage's own text (it can hold log
//! lines, which `getAppDeployment` shows with `edit` only).
//!
//! A step that fails ends the setup as `failed` with the step's message; the steps after it are
//! `skipped`, and what the earlier steps made stays (no rollback; the person can trash the
//! project: decision 8 of `panel/step3-remaining.md`). Messages are untrusted text (an app
//! archive or a migration can name things); an internal error shows a fixed text. The meters
//! of the preview, its build and the migrations are the caller's, as the deployment and
//! migration paths emit them.
//!
//! **Bounded, and what a restart does** (L2-D6). A save that finds the setup no longer
//! `running` (or fails) stops the runner before its next action. A setup runs at most [`SETUP_DEADLINE`]; then
//! its running step fails with a fixed text. The steps and their states are in
//! `template_setups.steps` after every change. A restarted server does **not** continue a
//! setup: [`sweep_stale`] (at start and every [`SWEEP_EVERY`], on every replica) fails every
//! setup that is still `running` [`STALE_AFTER`] after it started; no live runner is that old,
//! so the sweep never fails a setup that a runner of another replica still works on. The
//! person trashes the project and starts again.
//!
//! The end of a setup writes `template.instantiated` on the project folder (with the count of
//! nodes the setup made and the open placeholders), in the same transaction as the end state.
//!
//! # `getTemplateSetup` ([`get`])
//!
//! `view` on the project folder (else the same `404` as an unknown setup). With `wait`, the
//! answer is held up to 30 seconds until the setup changes (state, a step's state, a node or a
//! message), like `getAppDeployment`.

pub mod store;
#[cfg(test)]
mod tests;

pub use store::{MemorySetupStore, PgSetupStore, SetupEnd, SetupRow, SetupStore};

use super::source::GalleryTemplate;
use super::{GALLERY_PREFIX, MANIFEST_FILE, TemplateKind, TemplateRef, not_found};
use crate::actor::{Context, PrincipalKind};
use crate::apps::CreateApp;
use crate::apps::deployments::{CreateDeployment, SourceRequest};
use crate::authz::{self, Role};
use crate::databases::CreateDatabase;
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::NodeId;
use crate::nodes::{ChildOrder, CopyRequest, NewNode, Node, NodeKind, OnConflict};
use crate::paging::PageRequest;
use crate::services::Services;
use crate::sharing::Grantee;
use crate::tenants::MemberRole;
use bytes::Bytes;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use time::OffsetDateTime;
use uuid::Uuid;

/// The longest a setup runs.
pub const SETUP_DEADLINE: Duration = Duration::from_secs(20 * 60);
/// A setup still `running` this long after its start has no runner (the sweeper fails it).
pub const STALE_AFTER: Duration = Duration::from_secs(30 * 60);
/// How often the server sweeps.
pub const SWEEP_EVERY: Duration = Duration::from_secs(5 * 60);
/// The longest a new database may take to be `ready`.
pub const DATABASE_READY_WAIT: Duration = Duration::from_secs(3 * 60);
/// The longest hold of `getTemplateSetup`.
pub const MAX_WAIT: Duration = Duration::from_secs(30);
/// How often a held `getTemplateSetup` reads again (changes of other processes).
const POLL_EVERY: Duration = Duration::from_secs(1);
/// The most grantees of one placeholder (`InstantiateTemplateRequest.placeholders.*.maxItems`).
pub const MAX_GRANTEES: usize = 50;
/// The largest template file that a step reads into memory (a manifest, a migration, sample
/// data). An app archive is never read: the preview reads the project's copy.
pub const MAX_READ_BYTES: usize = 4 * 1024 * 1024;
/// The deepest folder level that the copy of a tenant template reads.
pub const MAX_COPY_DEPTH: usize = 16;
/// How often a migration that waits for a grant or an approval asks again.
const MIGRATION_RETRY: Duration = Duration::from_secs(3);
/// The hint of D-2's answer to an approval that waits for a person's decision.
const APPROVAL_PENDING_HINT: &str = "give the review_url of the request to your user";
/// The most migration files of one `database` step.
pub const MAX_MIGRATION_FILES: usize = 200;
/// The most bytes of all migration files of one `database` step together.
pub const MAX_MIGRATION_BYTES: usize = 16 * 1024 * 1024;
/// The name of the sample data's migration on the new database.
pub const SAMPLE_DATA_MIGRATION: &str = "9999_template_sample_data";
/// The gallery's issue templates that an `issues` folder gets (not `issue-error`, the template
/// of monitoring issues).
pub const DEFAULT_ISSUE_TEMPLATES: &[&str] = &["issue-bug", "issue-feature", "issue-question"];
/// The file of a project that names its template.
pub const PROJECT_FILE: &str = "project.yaml";
/// The message of a step that the sweeper failed.
pub const STALE_MESSAGE: &str =
    "the setup stopped (the server restarted); trash the project and start again";
/// The message of a step that ran past [`SETUP_DEADLINE`].
pub const DEADLINE_MESSAGE: &str = "the setup took too long and was stopped";
/// The message of a step that failed on an internal error (details in the server log).
const INTERNAL_MESSAGE: &str = "an internal error stopped this step";

// ---------------------------------------------------------------------------- the contract

/// `TemplateSetup.state`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupState {
    Running,
    Done,
    Failed,
}

/// `TemplateSetup.steps[].kind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    Folder,
    File,
    Database,
    App,
    Preview,
    IssueTemplate,
    SmartFolder,
    Grants,
}

/// `TemplateSetup.steps[].state`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    Pending,
    Running,
    Done,
    Failed,
    Skipped,
}

/// One step of `TemplateSetup.steps`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub name: String,
    pub kind: StepKind,
    pub state: StepState,
    pub node_id: Option<NodeId>,
    /// Untrusted text.
    pub message: Option<String>,
}

/// `TemplateSetup`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TemplateSetup {
    pub id: Uuid,
    pub template_id: String,
    pub template_version: String,
    pub project_id: NodeId,
    pub state: SetupState,
    pub steps: Vec<Step>,
    pub open_placeholders: Vec<String>,
    pub created_by: crate::actor::Actor,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

impl TemplateSetup {
    fn of(r: &SetupRow) -> Self {
        Self {
            id: r.id,
            template_id: r.template_id.clone(),
            template_version: r.template_version.clone(),
            project_id: r.project_node_id,
            state: r.state,
            steps: r.steps.clone(),
            open_placeholders: r.open_placeholders.clone(),
            created_by: r.created_by,
            created_at: r.created_at,
        }
    }
}

/// `InstantiateTemplateRequest`.
#[derive(Clone, Debug, Deserialize)]
pub struct InstantiateTemplate {
    pub parent_id: NodeId,
    pub name: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub placeholders: BTreeMap<String, Vec<Grantee>>,
}

fn invalid(pointer: &str, message: impl Into<String>) -> Error {
    Error::Api(
        ApiError::new(ErrorCode::ValidationFailed, message)
            .with_hint(pointer.to_string())
            .with_details(json!({ "pointer": pointer })),
    )
}

/// The one `404` of a setup the caller cannot read.
pub fn setup_not_found() -> Error {
    Error::not_found("template setup")
}

// ---------------------------------------------------------------------------- the plan

/// Where the template's files come from.
#[derive(Clone)]
enum Origin {
    Gallery(Arc<GalleryTemplate>),
    /// A template folder of the tenant and its path.
    Tenant {
        folder: Box<Node>,
        path: String,
    },
}

/// What one step does.
#[derive(Clone, Debug)]
enum Action {
    Copy,
    Folder {
        path: String,
        node_type: Option<String>,
        from: Option<String>,
    },
    Database {
        name: String,
        manifest: String,
        migrations: Option<String>,
        sample_data: Option<String>,
    },
    App {
        name: String,
    },
    Preview {
        /// The index of the app step.
        app_step: usize,
        archive: String,
    },
    IssueTemplates {
        /// The index of the folder step of the `issues` folder.
        folder_step: usize,
    },
    Grants,
}

/// A role placeholder that the caller filled.
#[derive(Clone, Debug)]
struct Filled {
    name: String,
    role: Role,
    /// A path in the project, or empty for the project folder.
    on: String,
    grantees: Vec<Grantee>,
}

/// Everything the runner needs.
#[derive(Clone)]
struct Plan {
    origin: Origin,
    actions: Vec<Action>,
    filled: Vec<Filled>,
    template_id: String,
    template_version: String,
    /// The `<base>/` folders of the app archives (never copied).
    archive_folders: Vec<String>,
}

fn step(name: impl Into<String>, kind: StepKind) -> Step {
    Step {
        name: name.into(),
        kind,
        state: StepState::Pending,
        node_id: None,
        message: None,
    }
}

fn role_of(name: &str) -> Option<Role> {
    match name {
        "view" => Some(Role::View),
        "comment" => Some(Role::Comment),
        "edit" => Some(Role::Edit),
        "manage" => Some(Role::Manage),
        _ => None,
    }
}

/// The steps of a manifest (checked by [`super::manifest::check`]).
fn plan_steps(manifest: &Value) -> (Vec<Action>, Vec<Step>, Vec<String>) {
    let mut actions = vec![Action::Copy];
    let mut steps = vec![step("template files", StepKind::File)];
    let mut archive_folders = Vec::new();
    let mut issue_folders = Vec::new();
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    for item in manifest
        .get("setup")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        if let Some(f) = item.get("folder") {
            let path = super::manifest::normal_path(&text(f, "path").unwrap_or_default());
            let node_type = text(f, "type");
            let kind = if node_type.as_deref() == Some(super::create::SMART_FOLDER_TYPE) {
                StepKind::SmartFolder
            } else {
                StepKind::Folder
            };
            if node_type.as_deref() == Some(super::create::ISSUES_TYPE) {
                issue_folders.push(actions.len());
            }
            steps.push(step(path.clone(), kind));
            actions.push(Action::Folder {
                path,
                node_type,
                from: text(f, "from").map(|p| super::manifest::normal_path(&p)),
            });
        } else if let Some(d) = item.get("database") {
            let name = text(d, "name").unwrap_or_default();
            steps.push(step(name.clone(), StepKind::Database));
            actions.push(Action::Database {
                name,
                manifest: text(d, "manifest").unwrap_or_default(),
                migrations: text(d, "migrations").map(|p| super::manifest::normal_path(&p)),
                sample_data: text(d, "sample_data"),
            });
        } else if let Some(a) = item.get("app") {
            let name = text(a, "name").unwrap_or_default();
            let archive = text(a, "archive").unwrap_or_default();
            if let Some(base) = archive.strip_suffix(super::source::ARCHIVE_SUFFIX) {
                archive_folders.push(super::manifest::normal_path(base));
            }
            let app_step = actions.len();
            steps.push(step(name.clone(), StepKind::App));
            actions.push(Action::App { name: name.clone() });
            if a.get("preview").and_then(Value::as_bool) != Some(false) {
                steps.push(step(format!("{name} preview"), StepKind::Preview));
                actions.push(Action::Preview { app_step, archive });
            }
        }
    }
    for folder_step in issue_folders {
        let name = match &actions[folder_step] {
            Action::Folder { path, .. } => format!("{path} issue templates"),
            _ => "issue templates".into(),
        };
        steps.push(step(name, StepKind::IssueTemplate));
        actions.push(Action::IssueTemplates { folder_step });
    }
    steps.push(step("role placeholders", StepKind::Grants));
    actions.push(Action::Grants);
    (actions, steps, archive_folders)
}

// ---------------------------------------------------------------------------- instantiate

/// Guests and agents of guests need `guests_create_resources` (decision 0004-10).
async fn check_guest_policy(s: &Services, ctx: &Context) -> Result<()> {
    let role = match ctx.actor.effective_user() {
        Some(user) => s.tenants.role_of(ctx.tenant, user).await?,
        None => None,
    };
    if matches!(
        role,
        Some(MemberRole::Member | MemberRole::Admin | MemberRole::Owner)
    ) {
        return Ok(());
    }
    if s.tenants
        .find(ctx.tenant)
        .await?
        .policy
        .guests_create_resources
    {
        Ok(())
    } else {
        Err(Error::Api(
            ApiError::new(
                ErrorCode::PermissionDenied,
                "guests may not make projects from templates in this space",
            )
            .with_hint("guests_create_resources"),
        ))
    }
}

/// `instantiateTemplate` (see the module docs).
pub async fn instantiate(
    s: &Services,
    ctx: &Context,
    template_id: &str,
    req: InstantiateTemplate,
    public_url: &str,
) -> Result<TemplateSetup> {
    if ctx.actor.actor.kind == PrincipalKind::ShareLink {
        return Err(Error::user_required());
    }
    // 2. The template.
    let (origin, manifest, version, id) = match TemplateRef::parse(template_id)
        .ok_or_else(not_found)?
    {
        TemplateRef::Gallery(slug) => {
            let t = s.templates.source().get(&slug).ok_or_else(not_found)?;
            let version = t.version().to_string();
            let manifest = t.manifest.clone();
            (
                Origin::Gallery(t),
                manifest,
                version,
                format!("{GALLERY_PREFIX}{slug}"),
            )
        }
        TemplateRef::Node(node) => {
            let folder = super::template_folder(s, ctx, node).await?;
            // A template folder inside a folder that is never copied (sessions, logs,
            // memory, `.agents`, an issue folder with report attachments) is refused, as
            // createTemplate refuses such a source.
            if in_excluded_place(s, ctx, &folder).await? {
                return Err(invalid(
                    "/template_id",
                    "a template that is, or is inside, a .agents, session, log, memory or issue folder is not used",
                ));
            }
            let path = s.nodes.path_of(ctx, folder.id).await?;
            let (m, v) = match super::read_manifest(s, ctx, &folder, Some(&path)).await? {
                Ok(x) => x,
                Err(p) => return Err(p.into_error()),
            };
            (
                Origin::Tenant {
                    folder: Box::new(folder),
                    path,
                },
                m,
                v.to_string(),
                node.to_string(),
            )
        }
    };
    if TemplateKind::of_manifest(&manifest) != TemplateKind::Project {
        return Err(invalid(
            "/template_id",
            "an issue template makes no project; use a project template",
        ));
    }
    // 3. `edit` on the parent, a live folder.
    authz::require(&*s.authz, &*s.nodes, ctx, req.parent_id, Role::Edit).await?;
    let parent = s.nodes.get(ctx, req.parent_id).await?;
    if parent.kind != NodeKind::Folder || parent.trashed_at.is_some() {
        return Err(invalid("/parent_id", "the parent is not a folder"));
    }
    // 4. Guests.
    check_guest_policy(s, ctx).await?;
    // 5. The body.
    let name = crate::nodes::validate_name(&req.name)?;
    if let Some(v) = &req.version
        && *v != version
    {
        return Err(invalid(
            "/version",
            format!("this version of the template is not available; the newest is {version}"),
        ));
    }
    let placeholders = manifest
        .get("placeholders")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut filled = Vec::new();
    for (key, grantees) in &req.placeholders {
        let pointer = format!("/placeholders/{key}");
        let Some(p) = placeholders.get(key) else {
            return Err(invalid(&pointer, "the template has no such placeholder"));
        };
        if grantees.len() > MAX_GRANTEES {
            return Err(invalid(
                &pointer,
                format!("a placeholder takes at most {MAX_GRANTEES} grantees"),
            ));
        }
        for g in grantees {
            crate::sharing::rules::check_grantee(g)
                .map_err(|_| invalid(&pointer, "a grantee of the placeholder is not valid"))?;
        }
        if grantees.is_empty() {
            continue;
        }
        let Some(role) = p.get("role").and_then(Value::as_str).and_then(role_of) else {
            return Err(invalid(
                &pointer,
                "an app role placeholder is filled after the app's first publish (addAppRoleGrant)",
            ));
        };
        filled.push(Filled {
            name: key.clone(),
            role,
            on: p
                .get("on")
                .and_then(Value::as_str)
                .map(super::manifest::normal_path)
                .unwrap_or_default(),
            grantees: grantees.clone(),
        });
    }
    let open_placeholders: Vec<String> = placeholders
        .keys()
        .filter(|k| !filled.iter().any(|f| &f.name == *k))
        .cloned()
        .collect();
    let (actions, steps, archive_folders) = plan_steps(&manifest);
    // A database step runs D-2's migrations on a live database, which need `manage`: an agent
    // whose scope stops below `manage` is refused here, before anything is written, not after
    // the database exists (L2-D9).
    if ctx.actor.is_agent()
        && ctx
            .scope
            .as_ref()
            .is_some_and(|sc| sc.max_role < Role::Manage)
        && actions.iter().any(|a| matches!(a, Action::Database { .. }))
    {
        return Err(Error::Api(
            ApiError::new(
                ErrorCode::ScopeExceeded,
                "this template makes a database, and its migrations need an agent scope of manage",
            )
            .with_hint(
                "ask the user to widen the agent's scope to manage, or to start the project",
            ),
        ));
    }

    // Writes: the project folder, project.yaml, the setup row.
    let project = s
        .nodes
        .create(
            ctx,
            NewNode {
                parent_id: req.parent_id,
                name: name.clone(),
                kind: NodeKind::Folder,
                node_type: None,
                link: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await?
        .value;
    let row = SetupRow {
        tenant_id: ctx.tenant,
        id: Uuid::now_v7(),
        template_id: id.clone(),
        template_version: version.clone(),
        project_node_id: project.id,
        state: SetupState::Running,
        steps,
        open_placeholders,
        created_by: ctx.actor,
        created_at: crate::now(),
        finished_at: None,
    };
    let started = async {
        write_file(
            s,
            ctx,
            project.id,
            PROJECT_FILE,
            Bytes::from(project_text(&id, &version)),
            None,
        )
        .await?;
        s.template_setups.insert(&row).await
    }
    .await;
    if let Err(e) = started {
        drop_project(s, ctx, &project).await;
        return Err(e);
    }
    let plan = Plan {
        origin,
        actions,
        filled,
        template_id: id,
        template_version: version,
        archive_folders,
    };
    let runner = Runner {
        s: s.clone(),
        ctx: ctx.clone(),
        id: row.id,
        project: project.clone(),
        steps: row.steps.clone(),
        made: Vec::new(),
        nodes_created: 2,
        open: row.open_placeholders.len(),
        current: 0,
        public_url: public_url.to_string(),
        plan,
    };
    // The steps read what the request wrote (the freshness floor of the request).
    tokio::spawn(crate::authz::in_current_request(runner.run()));
    Ok(TemplateSetup::of(&row))
}

/// A folder that is never copied: a session, log or memory folder, an issue folder (report
/// attachments), or `.agents`.
fn excluded_container(n: &Node) -> bool {
    let t = n.node_type.as_deref().unwrap_or_default();
    super::create::NEVER_TYPES.contains(&t)
        || t == super::create::ISSUES_TYPE
        || crate::nodes::name_key(&n.name) == super::create::AGENTS_FOLDER
}

/// Whether a tenant template folder is, or is inside, an excluded folder.
async fn in_excluded_place(s: &Services, ctx: &Context, folder: &Node) -> Result<bool> {
    Ok(excluded_container(folder)
        || s.nodes
            .ancestor_nodes(ctx, folder.id)
            .await?
            .iter()
            .any(excluded_container))
}

/// The text of `project.yaml`: one comment line, then JSON (JSON is YAML).
pub fn project_text(template_id: &str, version: &str) -> String {
    format!(
        "# project.yaml, made by instantiateTemplate: the template this project came from\n{}\n",
        serde_json::to_string_pretty(&json!({
            "template_ref": { "template_id": template_id, "version": version }
        }))
        .unwrap_or_default()
    )
}

/// Moves a project folder whose setup could not start to the trash; a caller who may not trash
/// frees the name at least.
async fn drop_project(s: &Services, ctx: &Context, project: &Node) {
    if s.nodes.trash(ctx, project.id, None).await.is_err() {
        let renamed = s
            .nodes
            .rename(
                ctx,
                project.id,
                format!("{} (failed setup)", project.name)
                    .chars()
                    .take(crate::nodes::MAX_NAME_CHARS)
                    .collect(),
                OnConflict::Rename,
                None,
            )
            .await;
        tracing::warn!(
            tenant = %ctx.tenant,
            node = %project.id,
            renamed = renamed.is_ok(),
            "instantiateTemplate could not start and could not trash the project folder"
        );
    }
}

// ---------------------------------------------------------------------------- get

/// `getTemplateSetup` (see the module docs).
pub async fn get(s: &Services, ctx: &Context, id: Uuid, wait: Duration) -> Result<TemplateSetup> {
    if ctx.actor.actor.kind == PrincipalKind::ShareLink {
        return Err(Error::user_required());
    }
    let store = &s.template_setups;
    let first = store
        .get(ctx.tenant, id)
        .await?
        .ok_or_else(setup_not_found)?;
    match authz::require(&*s.authz, &*s.nodes, ctx, first.project_node_id, Role::View).await {
        Ok(()) => {}
        Err(Error::Api(a))
            if matches!(
                a.code,
                ErrorCode::NotFound | ErrorCode::PermissionDenied | ErrorCode::ScopeExceeded
            ) =>
        {
            return Err(setup_not_found());
        }
        Err(e) => return Err(e),
    }
    let wait = wait.min(MAX_WAIT);
    if wait.is_zero() || first.state != SetupState::Running {
        return Ok(TemplateSetup::of(&first));
    }
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let notified = store.changed().notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let now = store
            .get(ctx.tenant, id)
            .await?
            .ok_or_else(setup_not_found)?;
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if now.state != first.state || now.steps != first.steps || left.is_zero() {
            return Ok(TemplateSetup::of(&now));
        }
        tokio::select! {
            _ = &mut notified => {}
            _ = tokio::time::sleep(left.min(POLL_EVERY)) => {}
        }
    }
}

// ---------------------------------------------------------------------------- the sweeper

/// Fails the setups that have no runner any more (see the module docs).
pub async fn sweep_stale(store: &dyn SetupStore) -> Result<usize> {
    store.fail_stale(STALE_AFTER, STALE_MESSAGE).await
}

/// Runs [`sweep_stale`] at once and then every [`SWEEP_EVERY`], as a task of the server.
pub async fn run_sweeper(store: Arc<dyn SetupStore>) {
    let mut tick = tokio::time::interval(SWEEP_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        match sweep_stale(&*store).await {
            Ok(0) => {}
            Ok(n) => tracing::warn!(failed = n, "template setups without a runner were failed"),
            Err(e) => tracing::warn!(error = %e, "the sweep of template setups failed"),
        }
    }
}

// ---------------------------------------------------------------------------- the runner

/// The background task of one setup.
struct Runner {
    s: Services,
    ctx: Context,
    id: Uuid,
    project: Node,
    steps: Vec<Step>,
    /// The node each step made (by step index).
    made: Vec<Option<NodeId>>,
    /// The nodes the setup made (the project folder and `project.yaml` to start with).
    nodes_created: u64,
    /// The count of open placeholders (the journal entry).
    open: usize,
    /// The index of the running step.
    current: usize,
    /// The public origin (the grant prompt URL of an agent's migration).
    public_url: String,
    plan: Plan,
}

/// The text of an error for a step's message.
fn message_of(e: &Error) -> String {
    match e {
        Error::Api(a) => match &a.hint {
            Some(h) if !h.is_empty() => format!("{} ({h})", a.message),
            _ => a.message.clone(),
        },
        _ => INTERNAL_MESSAGE.to_string(),
    }
}

fn step_failed(message: impl Into<String>) -> Error {
    Error::Api(ApiError::new(ErrorCode::ValidationFailed, message))
}

impl Runner {
    async fn run(mut self) {
        self.made = vec![None; self.steps.len()];
        let outcome = tokio::time::timeout(SETUP_DEADLINE, self.run_steps()).await;
        if outcome.is_err() {
            // The steps as the runner last had them (the dropped future only borrowed them):
            // the running step fails, the rest is skipped, with the end entry as always.
            self.steps = store::failed_steps(&self.steps, DEADLINE_MESSAGE);
            self.save(Some(SetupState::Failed)).await;
        }
    }

    /// Writes the steps; `false` when the row is no longer running (the sweeper ended it) or
    /// the write failed: the runner then stops before any further action.
    async fn save(&self, end: Option<SetupState>) -> bool {
        let end = end.map(|state| SetupEnd {
            state,
            entry: Some(json!({
                "setup_id": self.id,
                "template_id": self.plan.template_id,
                "template_version": self.plan.template_version,
                "nodes_created": self.nodes_created,
                "open_placeholders": self.open,
            })),
        });
        match self
            .s
            .template_setups
            .save(&self.ctx, self.id, &self.steps, end)
            .await
        {
            Ok(true) => true,
            Ok(false) => {
                tracing::warn!(tenant = %self.ctx.tenant, setup = %self.id, "a template setup ended without its runner; the runner stops");
                false
            }
            Err(e) => {
                tracing::warn!(tenant = %self.ctx.tenant, setup = %self.id, error = %e, "could not save a template setup; the runner stops");
                false
            }
        }
    }

    async fn run_steps(&mut self) {
        let project_path = match self.s.nodes.path_of(&self.ctx, self.project.id).await {
            Ok(p) => p,
            Err(e) => {
                self.steps[0].state = StepState::Failed;
                self.steps[0].message = Some(message_of(&e));
                self.finish_failed(0).await;
                return;
            }
        };
        for i in 0..self.steps.len() {
            self.steps[i].state = StepState::Running;
            self.current = i;
            if !self.save(None).await {
                return;
            }
            let action = self.plan.actions[i].clone();
            match self.run_action(&action, &project_path).await {
                Ok(node) => {
                    self.made[i] = node;
                    self.steps[i].node_id = node;
                    self.steps[i].state = StepState::Done;
                }
                Err(e) => {
                    if !matches!(e, Error::Api(_)) {
                        tracing::warn!(tenant = %self.ctx.tenant, setup = %self.id, step = i, error = %e, "a template setup step failed");
                    }
                    self.steps[i].state = StepState::Failed;
                    self.steps[i].message = Some(message_of(&e));
                    self.finish_failed(i).await;
                    return;
                }
            }
        }
        self.save(Some(SetupState::Done)).await;
    }

    async fn finish_failed(&mut self, failed: usize) {
        for s in self.steps.iter_mut().skip(failed + 1) {
            s.state = StepState::Skipped;
        }
        self.save(Some(SetupState::Failed)).await;
    }

    async fn run_action(&mut self, action: &Action, project_path: &str) -> Result<Option<NodeId>> {
        match action {
            Action::Copy => {
                let types: HashMap<String, String> = self
                    .plan
                    .actions
                    .iter()
                    .filter_map(|a| match a {
                        Action::Folder {
                            path,
                            node_type: Some(t),
                            ..
                        } => Some((path.clone(), t.clone())),
                        _ => None,
                    })
                    .collect();
                let n = match &self.plan.origin {
                    Origin::Gallery(t) => {
                        copy_gallery(
                            &self.s,
                            &self.ctx,
                            self.project.id,
                            t,
                            &self.plan.archive_folders,
                            &types,
                        )
                        .await?
                    }
                    Origin::Tenant { folder, .. } => {
                        // Again at the copy: the template may have moved since the `202`.
                        let now = template_now(&self.s, &self.ctx, folder.id).await?;
                        if in_excluded_place(&self.s, &self.ctx, &now).await? {
                            return Err(step_failed(
                                "the template is now inside a folder whose files are never copied",
                            ));
                        }
                        copy_tenant(
                            &self.s,
                            &self.ctx,
                            folder,
                            self.project.id,
                            &self.plan.archive_folders,
                            &types,
                        )
                        .await?
                    }
                };
                self.nodes_created += n;
                Ok(None)
            }
            Action::Folder {
                path,
                node_type,
                from,
            } => {
                let (node, made) = ensure_folder(
                    &self.s,
                    &self.ctx,
                    self.project.id,
                    project_path,
                    path,
                    node_type.as_deref(),
                    from.as_deref(),
                )
                .await?;
                self.nodes_created += made;
                Ok(Some(node))
            }
            Action::Database {
                name,
                manifest,
                migrations,
                sample_data,
            } => {
                let db = self
                    .database(
                        name,
                        manifest,
                        migrations.as_deref(),
                        sample_data.as_deref(),
                    )
                    .await?;
                Ok(Some(db))
            }
            Action::App { name } => {
                let app = self
                    .s
                    .apps
                    .create(
                        &self.ctx,
                        CreateApp {
                            parent_id: self.project.id,
                            name: name.clone(),
                            settings: None,
                            on_conflict: OnConflict::Fail,
                            reuse_retired_address: false,
                        },
                    )
                    .await?
                    .value;
                self.nodes_created += 1;
                Ok(Some(app.node.id))
            }
            Action::Preview { app_step, archive } => {
                let app = self.made[*app_step].ok_or_else(|| {
                    Error::Internal("templates: a preview without its app".into())
                })?;
                self.preview(app, project_path, archive).await?;
                Ok(Some(app))
            }
            Action::IssueTemplates { folder_step } => {
                let folder = self.made[*folder_step].ok_or_else(|| {
                    Error::Internal("templates: issue templates without their folder".into())
                })?;
                let n = issue_templates(&self.s, &self.ctx, folder).await?;
                self.nodes_created += n;
                Ok(Some(folder))
            }
            Action::Grants => {
                for f in self.plan.filled.clone() {
                    let node = if f.on.is_empty() {
                        self.project.id
                    } else {
                        child_at(&self.s, &self.ctx, self.project.id, project_path, &f.on)
                            .await?
                            .ok_or_else(|| {
                                step_failed(format!(
                                    "the placeholder {:?} names {:?}, which is not in the project",
                                    f.name, f.on
                                ))
                            })?
                            .id
                    };
                    for g in &f.grantees {
                        self.s
                            .sharing
                            .add_grant(&self.ctx, node, g.clone(), f.role)
                            .await
                            .map_err(|e| {
                                step_failed(format!(
                                    "the placeholder {:?} could not be filled: {}",
                                    f.name,
                                    message_of(&e)
                                ))
                            })?;
                    }
                }
                Ok(None)
            }
        }
    }

    /// The database step (see the module docs).
    async fn database(
        &mut self,
        name: &str,
        manifest_path: &str,
        migrations: Option<&str>,
        sample_data: Option<&str>,
    ) -> Result<NodeId> {
        let s = self.s.clone();
        let ctx = self.ctx.clone();
        let raw = read_template_file(&s, &ctx, &self.plan.origin, manifest_path).await?;
        let text = std::str::from_utf8(&raw)
            .map_err(|_| step_failed("the database manifest is not UTF-8 text"))?;
        let manifest = crate::apps::deployments::yaml::parse(text)
            .map_err(|e| step_failed(format!("the database manifest is not valid YAML: {e}")))?;
        let db = s
            .databases
            .create(
                &ctx,
                CreateDatabase {
                    parent_id: self.project.id,
                    name: name.to_string(),
                    manifest,
                    // Always empty: never a copy of another database (no `full` data).
                    source: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await?
            .value;
        let id = db.node.id;
        self.nodes_created += 1;
        // Ready before a migration runs.
        let deadline = tokio::time::Instant::now() + DATABASE_READY_WAIT;
        loop {
            let d = s.databases.get(&ctx, id).await?;
            match d.status.state {
                crate::providers::ProviderState::Ready => break,
                crate::providers::ProviderState::Failed => {
                    return Err(step_failed(
                        d.status
                            .message
                            .unwrap_or_else(|| "the database could not be made".into()),
                    ));
                }
                _ if tokio::time::Instant::now() >= deadline => {
                    return Err(step_failed("the database was not ready in time"));
                }
                _ => tokio::time::sleep(Duration::from_millis(250)).await,
            }
        }
        if let Some(dir) = migrations {
            // Names and sizes first (bounded), then one file at a time: read, run, drop.
            for file in list_sql(&s, &ctx, &self.plan.origin, dir).await? {
                let bytes = read_sql(&s, &ctx, &self.plan.origin, &file).await?;
                let up = String::from_utf8(bytes.to_vec()).map_err(|_| {
                    step_failed(format!("the migration {} is not UTF-8 text", file.name))
                })?;
                let name = file.name.trim_end_matches(".sql").to_string();
                self.migrate(id, &name, up).await?;
            }
        }
        if let Some(path) = sample_data {
            let bytes = read_template_file(&s, &ctx, &self.plan.origin, path).await?;
            let up = String::from_utf8(bytes.to_vec())
                .map_err(|_| step_failed("the sample data is not UTF-8 text"))?;
            self.migrate(id, SAMPLE_DATA_MIGRATION, up).await?;
        }
        Ok(id)
    }

    /// Sets the message of the running step (what it waits for) and saves it.
    async fn waiting(&mut self, message: String) -> Result<()> {
        if self.steps[self.current].message.as_deref() != Some(message.as_str()) {
            self.steps[self.current].message = Some(message);
            if !self.save(None).await {
                return Err(step_failed("the setup ended"));
            }
        }
        Ok(())
    }

    /// One migration of the new database through `applyDatabaseMigration`'s own path (L2-D1):
    /// every check of D-2 applies to the caller. An agent on the new (live) database needs its
    /// user's `write_live` grant and a person's approval, as always: the step waits for them
    /// (until the setup's deadline), and its message says what it waits for.
    async fn migrate(&mut self, db: NodeId, name: &str, up: String) -> Result<()> {
        use crate::databases::migrations::{Applied, ApplyMigration};
        let s = self.s.clone();
        let ctx = self.ctx.clone();
        let data_classes = super::manifest::parse_classes_header(&up)
            .map_err(|e| step_failed(format!("the migration {name}: {e}")))?
            .into_iter()
            .map(|(k, v)| {
                serde_json::from_value::<ruum_dbengine::DataClass>(json!(v))
                    .map(|c| (k, c))
                    .map_err(|_| step_failed(format!("the migration {name}: a class is not valid")))
            })
            .collect::<Result<HashMap<_, _>>>()?;
        let mut approval_id = None;
        loop {
            let req = ApplyMigration {
                name: name.to_string(),
                up: up.clone(),
                approval_id,
                // The author's classes of the `-- ruum:classes` header: D-2 checks them,
                // confirms them for a person with `manage` and stores them as suggestions
                // otherwise.
                data_classes: Some(data_classes.clone()),
                dry_run: None,
            };
            match s
                .databases
                .apply_migration(&ctx, db, req, &self.public_url)
                .await
            {
                Ok(Applied::Ran(_)) => break,
                Ok(Applied::Approval(a)) => {
                    approval_id = Some(a.id);
                    self.waiting(format!(
                        "the migration {name} waits for a person's approval (database approval {})",
                        a.id
                    ))
                    .await?;
                }
                Err(Error::Api(a)) if a.code == ErrorCode::WriteGrantRequired => {
                    self.waiting(format!(
                        "the migration {name} waits for a write grant (write_live) from the agent's user: {}",
                        a.hint.unwrap_or_default()
                    ))
                    .await?;
                }
                Err(Error::Api(a))
                    if a.code == ErrorCode::Conflict
                        && approval_id.is_some()
                        && a.hint.as_deref() == Some(APPROVAL_PENDING_HINT) => {}
                Err(Error::Api(a))
                    if matches!(
                        a.code,
                        ErrorCode::MigrationFailed | ErrorCode::StatementTimeout
                    ) =>
                {
                    // Never the engine's text: the setup is read with `view`.
                    return Err(step_failed(format!(
                        "the migration {name} failed{}; listDatabaseMigrations shows its error",
                        a.sqlstate
                            .map(|c| format!(" (SQLSTATE {c})"))
                            .unwrap_or_default()
                    )));
                }
                Err(e) => return Err(e),
            }
            tokio::time::sleep(MIGRATION_RETRY).await;
        }
        self.steps[self.current].message = None;
        Ok(())
    }

    /// The preview step: `createAppDeployment` as the caller, then the wait for its end.
    async fn preview(&mut self, app: NodeId, project_path: &str, archive: &str) -> Result<()> {
        let s = self.s.clone();
        let ctx = self.ctx.clone();
        let file = child_at(&s, &ctx, self.project.id, project_path, archive)
            .await?
            .filter(|n| n.kind == NodeKind::File)
            .ok_or_else(|| {
                step_failed(format!("the app archive {archive:?} is not in the project"))
            })?;
        let req = || CreateDeployment {
            source: SourceRequest {
                kind: "file".into(),
                node_id: file.id,
                version_id: None,
            },
            label: Some("from the template".into()),
            draft: None,
        };
        // A new app's row can come a moment after its node (`409`, "try again").
        let mut tries = 0;
        let d = loop {
            match s.apps.create_deployment(&ctx, app, req()).await {
                Ok(d) => break d,
                Err(Error::Api(a))
                    if a.code == ErrorCode::Conflict
                        && a.hint.as_deref() == Some("try again in a few seconds")
                        && tries < 20 =>
                {
                    tries += 1;
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                Err(e) => return Err(e),
            }
        };
        let mut now = d;
        while now.state.is_moving() {
            now = s.apps.get_deployment(&ctx, app, now.id, MAX_WAIT).await?;
        }
        if now.state == crate::apps::store::DeploymentState::Ready {
            return Ok(());
        }
        let stage = now
            .stages
            .iter()
            .find(|st| st.get("state").and_then(Value::as_str) == Some("failed"))
            .cloned();
        // The stage's own text can hold log lines (`getAppDeployment` shows it with `edit`
        // only): the setup, read with `view`, names the stage, its code and the deployment.
        let message = stage
            .as_ref()
            .map(|st| {
                let name = st.get("name").and_then(Value::as_str).unwrap_or("a stage");
                let code = st
                    .get("error")
                    .and_then(|e| e.get("code"))
                    .and_then(Value::as_str)
                    .map(|h| format!(" ({h})"))
                    .unwrap_or_default();
                format!(
                    "the preview {} failed in the stage {name}{code}; getAppDeployment shows the details",
                    now.id
                )
            })
            .unwrap_or_else(|| format!("the preview {} did not become ready", now.id));
        Err(step_failed(message))
    }
}

// ---------------------------------------------------------------------------- the steps

/// D-2's name pattern: four digits, `_`, then lower-case letters, digits and `_`.
pub fn valid_migration_name(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() >= 6
        && b.len() <= 105
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'_'
        && b[5..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// The content type of a file by its name.
fn content_type(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    let ext = lower.rsplit_once('.').map(|(_, e)| e).unwrap_or_default();
    match ext {
        "yaml" | "yml" => "application/yaml",
        "md" => "text/markdown",
        "sql" => "application/sql",
        "gz" => "application/gzip",
        "json" => "application/json",
        "js" | "mjs" | "cjs" => "text/javascript",
        "ts" => "text/plain",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "txt" => "text/plain",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        _ => "application/octet-stream",
    }
}

/// A new file with `data`.
async fn write_file(
    s: &Services,
    ctx: &Context,
    parent: NodeId,
    name: &str,
    data: Bytes,
    node_type: Option<&str>,
) -> Result<Node> {
    let ct = content_type(name);
    let file = s
        .nodes
        .create(
            ctx,
            NewNode {
                parent_id: parent,
                name: name.to_string(),
                kind: NodeKind::File,
                node_type: Some(node_type.unwrap_or(ct).to_string()),
                link: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await?
        .value;
    s.transfers
        .put_content_with(ctx, file.id, data, Some(ct.to_string()), None, false)
        .await?;
    Ok(file)
}

/// Whether `path` (relative, `/` separators) is inside one of `folders`, or is one.
fn under(path: &str, folders: &[String]) -> bool {
    // Node names compare without case (`name_key`), so paths do too.
    let path = crate::nodes::name_key(path);
    folders.iter().any(|f| {
        let f = crate::nodes::name_key(f);
        path == f || path.starts_with(&format!("{f}/"))
    })
}

/// The declared type of a folder path (paths compare without case).
fn declared_type(types: &HashMap<String, String>, path: &str) -> Option<String> {
    let key = crate::nodes::name_key(path);
    types
        .iter()
        .find(|(p, _)| crate::nodes::name_key(p) == key)
        .map(|(_, t)| t.clone())
}

/// Copies a gallery template's files into the project. Returns how many nodes it made.
async fn copy_gallery(
    s: &Services,
    ctx: &Context,
    project: NodeId,
    t: &GalleryTemplate,
    archive_folders: &[String],
    types: &HashMap<String, String>,
) -> Result<u64> {
    let mut folders: HashMap<String, NodeId> = HashMap::new();
    let mut made = 0;
    for (path, data) in &t.files {
        let key = crate::nodes::name_key(path);
        if key == MANIFEST_FILE || key == PROJECT_FILE || under(path, archive_folders) {
            continue;
        }
        let (dir, name) = match path.rsplit_once('/') {
            Some((d, n)) => (d, n),
            None => ("", path.as_str()),
        };
        let mut parent = project;
        let mut at = String::new();
        for seg in dir.split('/').filter(|x| !x.is_empty()) {
            at = if at.is_empty() {
                seg.to_string()
            } else {
                format!("{at}/{seg}")
            };
            parent = match folders.get(&at) {
                Some(id) => *id,
                None => {
                    let f = s
                        .nodes
                        .create(
                            ctx,
                            NewNode {
                                parent_id: parent,
                                name: seg.to_string(),
                                kind: NodeKind::Folder,
                                node_type: declared_type(types, &at),
                                link: None,
                                on_conflict: OnConflict::Fail,
                            },
                        )
                        .await?
                        .value
                        .id;
                    made += 1;
                    folders.insert(at.clone(), f);
                    f
                }
            };
        }
        write_file(s, ctx, parent, name, data.clone(), None).await?;
        made += 1;
    }
    Ok(made)
}

/// Every live child of a folder, all pages, at most `limit`.
async fn children(s: &Services, ctx: &Context, folder: NodeId, limit: usize) -> Result<Vec<Node>> {
    let mut out = Vec::new();
    let mut cursor = None;
    loop {
        let page = s
            .nodes
            .list_children(
                ctx,
                folder,
                ChildOrder::Name,
                PageRequest {
                    cursor: cursor.take(),
                    limit: Some(crate::paging::MAX_PAGE_SIZE),
                },
            )
            .await?;
        out.extend(page.items);
        if out.len() > limit {
            return Err(step_failed(format!(
                "the template has more than {limit} files and folders"
            )));
        }
        match page.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    Ok(out)
}

/// Copies a tenant template folder into the project (folders and files only). Returns how many
/// nodes it made.
async fn copy_tenant(
    s: &Services,
    ctx: &Context,
    folder: &Node,
    project: NodeId,
    archive_folders: &[String],
    types: &HashMap<String, String>,
) -> Result<u64> {
    let max = crate::nodes::rules::MAX_COPY_NODES;
    let mut made: u64 = 0;
    // (source, copy, path, depth, inside an issues folder)
    let mut queue: VecDeque<(NodeId, NodeId, String, usize, bool)> = VecDeque::new();
    queue.push_back((folder.id, project, String::new(), 0, false));
    while let Some((src, dst, rel, depth, issues)) = queue.pop_front() {
        if depth >= MAX_COPY_DEPTH {
            return Err(step_failed(format!(
                "the template has more than {MAX_COPY_DEPTH} levels of folders"
            )));
        }
        for child in children(s, ctx, src, max).await? {
            let crel = if rel.is_empty() {
                child.name.clone()
            } else {
                format!("{rel}/{}", child.name)
            };
            let t = child.node_type.as_deref().unwrap_or_default();
            if super::create::NEVER_TYPES.contains(&t)
                || crate::nodes::name_key(&child.name) == super::create::AGENTS_FOLDER
            {
                continue;
            }
            // Inside an issues folder only issue templates (never report attachments).
            if issues && !(child.kind == NodeKind::File && t == super::create::ISSUE_TEMPLATE_TYPE)
            {
                continue;
            }
            match child.kind {
                // Databases and apps come only from setup steps (never their data or secrets).
                NodeKind::Typed | NodeKind::Link => continue,
                NodeKind::Folder => {
                    if under(&crel, archive_folders) {
                        continue;
                    }
                    let node_type = child
                        .node_type
                        .clone()
                        .or_else(|| declared_type(types, &crel));
                    let is_issues = node_type.as_deref() == Some(super::create::ISSUES_TYPE);
                    let f = s
                        .nodes
                        .create(
                            ctx,
                            NewNode {
                                parent_id: dst,
                                name: child.name.clone(),
                                kind: NodeKind::Folder,
                                node_type,
                                link: None,
                                on_conflict: OnConflict::Fail,
                            },
                        )
                        .await?
                        .value
                        .id;
                    queue.push_back((child.id, f, crel, depth + 1, is_issues));
                }
                NodeKind::File => {
                    let root_file = rel.is_empty()
                        && [MANIFEST_FILE, PROJECT_FILE]
                            .contains(&crate::nodes::name_key(&child.name).as_str());
                    if root_file || under(&crel, archive_folders) {
                        continue;
                    }
                    s.nodes
                        .copy(
                            ctx,
                            child.id,
                            CopyRequest {
                                parent_id: dst,
                                name: None,
                                on_conflict: OnConflict::Fail,
                            },
                        )
                        .await?;
                }
            }
            made += 1;
            if made as usize > max {
                return Err(step_failed(format!(
                    "the template has more than {max} files and folders"
                )));
            }
        }
    }
    Ok(made)
}

/// The template folder as it is now (`view`), or the step fails.
async fn template_now(s: &Services, ctx: &Context, id: NodeId) -> Result<Node> {
    let n = s.nodes.get(ctx, id).await?;
    if !super::is_template_folder(&n) {
        return Err(step_failed("the template folder is gone or in the trash"));
    }
    Ok(n)
}

/// The node at `rel` in the project, or `None`.
async fn child_at(
    s: &Services,
    ctx: &Context,
    project: NodeId,
    project_path: &str,
    rel: &str,
) -> Result<Option<Node>> {
    let path = format!("{}/{}", project_path.trim_end_matches('/'), rel);
    match s.nodes.get_by_path(ctx, &path).await {
        Ok(n) => {
            // The path stays inside the project (the template's paths are relative and have
            // no `..`; checked again here).
            if n.id == project || s.nodes.ancestors(ctx, n.id).await?.contains(&project) {
                Ok(Some(n))
            } else {
                Ok(None)
            }
        }
        Err(Error::Api(a)) if a.code == ErrorCode::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// The folder step. Returns the folder and how many nodes it made.
async fn ensure_folder(
    s: &Services,
    ctx: &Context,
    project: NodeId,
    project_path: &str,
    path: &str,
    node_type: Option<&str>,
    from: Option<&str>,
) -> Result<(NodeId, u64)> {
    if let Some(n) = child_at(s, ctx, project, project_path, path).await? {
        if n.kind != NodeKind::Folder {
            return Err(step_failed(format!(
                "{path:?} is in the project and is not a folder"
            )));
        }
        // The copy gives a declared type to the folders it makes; a copied folder of another
        // type is not the folder the step declares.
        if node_type.is_some() && n.node_type.as_deref() != node_type {
            return Err(step_failed(format!(
                "{path:?} is in the template with another folder type than its setup step declares"
            )));
        }
        return Ok((n.id, 0));
    }
    let segs: Vec<&str> = path.split('/').filter(|x| !x.is_empty()).collect();
    let mut parent = project;
    let mut made = 0;
    let mut at = String::new();
    for (k, seg) in segs.iter().enumerate() {
        at = if at.is_empty() {
            (*seg).to_string()
        } else {
            format!("{at}/{seg}")
        };
        let last = k + 1 == segs.len();
        if let Some(n) = child_at(s, ctx, project, project_path, &at).await? {
            if n.kind != NodeKind::Folder {
                return Err(step_failed(format!(
                    "{at:?} is in the project and is not a folder"
                )));
            }
            parent = n.id;
            continue;
        }
        if last && let Some(from) = from.filter(|f| *f != path) {
            let src = child_at(s, ctx, project, project_path, from)
                .await?
                .filter(|n| n.kind == NodeKind::Folder)
                .ok_or_else(|| step_failed(format!("the folder {from:?} is not in the project")))?;
            // Never from a folder whose files are never copied (a session, log, memory, issue or
            // `.agents` folder, or one inside it).
            if excluded_container(&src) {
                return Err(excluded_read(from));
            }
            refuse_excluded(s, ctx, project, &src, from).await?;
            let copied = s
                .nodes
                .create(
                    ctx,
                    NewNode {
                        parent_id: parent,
                        name: (*seg).to_string(),
                        kind: NodeKind::Folder,
                        node_type: node_type.map(str::to_string),
                        link: None,
                        on_conflict: OnConflict::Fail,
                    },
                )
                .await?
                .value;
            // The copy rules of the template copy (never a typed node, link, session, log,
            // memory or attachment), never the generic copy (which copies a database's data).
            let n = copy_tenant(s, ctx, &src, copied.id, &[], &HashMap::new()).await?;
            return Ok((copied.id, made + 1 + n));
        }
        parent = s
            .nodes
            .create(
                ctx,
                NewNode {
                    parent_id: parent,
                    name: (*seg).to_string(),
                    kind: NodeKind::Folder,
                    node_type: if last {
                        node_type.map(str::to_string)
                    } else {
                        None
                    },
                    link: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await?
            .value
            .id;
        made += 1;
    }
    Ok((parent, made))
}

/// The issue templates of an `issues` folder (L2-D5): none when the copy brought one.
async fn issue_templates(s: &Services, ctx: &Context, folder: NodeId) -> Result<u64> {
    let kids = children(s, ctx, folder, crate::nodes::rules::MAX_COPY_NODES).await?;
    if kids.iter().any(|n| {
        n.kind == NodeKind::File
            && n.node_type.as_deref() == Some(super::create::ISSUE_TEMPLATE_TYPE)
    }) {
        return Ok(0);
    }
    let mut made = 0;
    for slug in DEFAULT_ISSUE_TEMPLATES {
        let Some(t) = s.templates.source().get(slug) else {
            continue;
        };
        let short = slug.strip_prefix("issue-").unwrap_or(slug);
        let text = format!(
            "# An issue template of this folder, made by instantiateTemplate (template_ref names it)\n{}\n",
            serde_json::to_string_pretty(&json!({
                "template_ref": {
                    "template_id": format!("{GALLERY_PREFIX}{slug}"),
                    "version": t.version(),
                },
                "name": t.name(),
            }))
            .unwrap_or_default()
        );
        write_file(
            s,
            ctx,
            folder,
            &format!("{short}.yaml"),
            Bytes::from(text),
            Some(super::create::ISSUE_TEMPLATE_TYPE),
        )
        .await?;
        made += 1;
    }
    Ok(made)
}

/// Reads a file of the template (at most [`MAX_READ_BYTES`]).
async fn read_template_file(
    s: &Services,
    ctx: &Context,
    origin: &Origin,
    rel: &str,
) -> Result<Bytes> {
    let rel = super::manifest::normal_path(rel);
    match origin {
        Origin::Gallery(t) => {
            let b = t
                .files
                .get(&rel)
                .cloned()
                .ok_or_else(|| step_failed(format!("{rel:?} is not in the template")))?;
            if b.len() > MAX_READ_BYTES {
                return Err(step_failed(format!("{rel:?} is too large")));
            }
            Ok(b)
        }
        Origin::Tenant { folder, path } => {
            let node = child_at(s, ctx, folder.id, path, &rel)
                .await?
                .filter(|n| n.kind == NodeKind::File)
                .ok_or_else(|| step_failed(format!("{rel:?} is not in the template")))?;
            refuse_excluded(s, ctx, folder.id, &node, &rel).await?;
            read_node(s, ctx, &node, &rel).await
        }
    }
}

async fn read_node(s: &Services, ctx: &Context, node: &Node, rel: &str) -> Result<Bytes> {
    if node.size_bytes < 0 || node.size_bytes as usize > MAX_READ_BYTES {
        return Err(step_failed(format!("{rel:?} is too large")));
    }
    let content = s.transfers.open_content(ctx, node.id, None, None).await?;
    let mut out = Vec::with_capacity(content.total_size.min(MAX_READ_BYTES as u64) as usize);
    let mut body = content.body;
    while let Some(chunk) = body.next().await {
        out.extend_from_slice(&chunk?);
        if out.len() > MAX_READ_BYTES {
            return Err(step_failed(format!("{rel:?} is too large")));
        }
    }
    Ok(Bytes::from(out))
}

fn excluded_read(rel: &str) -> Error {
    step_failed(format!(
        "{rel:?} is in a folder whose files are never used by a setup (.agents, sessions, logs, memory, issues)"
    ))
}

/// A file the setup reads from a tenant template (a manifest, a migration, sample data) is
/// never inside an excluded folder below the template folder, as the copy never takes one.
async fn refuse_excluded(
    s: &Services,
    ctx: &Context,
    template: NodeId,
    node: &Node,
    rel: &str,
) -> Result<()> {
    let mut below = false;
    for a in s.nodes.ancestor_nodes(ctx, node.id).await? {
        if a.id == template {
            below = true;
            continue;
        }
        if below && excluded_container(&a) {
            return Err(excluded_read(rel));
        }
    }
    Ok(())
}

/// One migration file of a template (its content is read only when it runs).
struct SqlFile {
    name: String,
    /// The path in the template.
    rel: String,
    node: Option<Node>,
}

/// The `.sql` files directly in a folder of the template, by name: at most
/// [`MAX_MIGRATION_FILES`] and [`MAX_MIGRATION_BYTES`] together (checked on the sizes, before
/// any content is read).
async fn list_sql(s: &Services, ctx: &Context, origin: &Origin, dir: &str) -> Result<Vec<SqlFile>> {
    let dir = super::manifest::normal_path(dir);
    let mut out: Vec<(SqlFile, usize)> = Vec::new();
    match origin {
        Origin::Gallery(t) => {
            let prefix = format!("{dir}/");
            for (k, v) in &t.files {
                if let Some(file) = k.strip_prefix(&prefix)
                    && file.ends_with(".sql")
                    && !file.contains('/')
                {
                    out.push((
                        SqlFile {
                            name: file.to_string(),
                            rel: k.clone(),
                            node: None,
                        },
                        v.len(),
                    ));
                }
            }
        }
        Origin::Tenant { folder, path } => {
            let d = child_at(s, ctx, folder.id, path, &dir)
                .await?
                .filter(|n| n.kind == NodeKind::Folder)
                .ok_or_else(|| step_failed(format!("{dir:?} is not a folder of the template")))?;
            if excluded_container(&d) {
                return Err(excluded_read(&dir));
            }
            refuse_excluded(s, ctx, folder.id, &d, &dir).await?;
            for n in children(s, ctx, d.id, MAX_MIGRATION_FILES * 4).await? {
                if n.kind == NodeKind::File && n.name.ends_with(".sql") {
                    let size = n.size_bytes.max(0) as usize;
                    out.push((
                        SqlFile {
                            name: n.name.clone(),
                            rel: format!("{dir}/{}", n.name),
                            node: Some(n),
                        },
                        size,
                    ));
                }
            }
        }
    }
    if out.len() > MAX_MIGRATION_FILES {
        return Err(step_failed(format!(
            "a database step runs at most {MAX_MIGRATION_FILES} migrations"
        )));
    }
    let total: usize = out.iter().map(|(_, n)| *n).sum();
    if total > MAX_MIGRATION_BYTES || out.iter().any(|(_, n)| *n > MAX_READ_BYTES) {
        return Err(step_failed(format!(
            "the migrations of a database step have at most {MAX_MIGRATION_BYTES} bytes together and {MAX_READ_BYTES} each"
        )));
    }
    let mut files: Vec<SqlFile> = out.into_iter().map(|(f, _)| f).collect();
    files.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(files)
}

/// The content of one migration file.
async fn read_sql(s: &Services, ctx: &Context, origin: &Origin, f: &SqlFile) -> Result<Bytes> {
    match (&f.node, origin) {
        (Some(n), _) => read_node(s, ctx, n, &f.rel).await,
        (None, _) => read_template_file(s, ctx, origin, &f.rel).await,
    }
}
