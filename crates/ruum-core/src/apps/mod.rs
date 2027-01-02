//! Web apps (`docs/DESIGN.md`, section 9; `docs/STEP3.md`, area 1 "Web apps (control plane)").
//!
//! Card W-1 builds the provider `ruum.webapp` ([`provider`]), the stores ([`store`]), the slug
//! rules ([`slugs`]), the settings rules ([`settings`]), the manifest rules that need no runtime
//! ([`manifest`]), the placeholder plan limits ([`plan`]) and these operations of
//! `contracts/openapi.yaml`: `createApp`, `getApp`, `updateAppSettings`, `listAppDeployments`
//! and `getAppDeployment` (with `wait`, a long poll of at most 30 seconds).
//!
//! The other submodules belong to later cards and are empty here, so parallel cards edit only
//! their own file (as D-1 did for databases, decision 0004-33): `deployments` and `archive`
//! (W-2), `bindings` (B-1), `roles` (B-2), `secrets`, `domains`, `approvals` (W-3b, W-4),
//! `apis` (B-3), `check` (O-4).
//!
//! Rules of the operations (the permission table of `docs/STEP3.md`):
//!
//! - Share-link bearers call no app operation (`403 user_required`).
//! - `createApp` needs `edit` on the parent folder (agents: within their scope); a guest, or an
//!   agent of a guest, needs the tenant policy `guests_create_resources` (`403`, hint
//!   `guests_create_resources`); the plan's app count (`plan_limit_reached`). The slug comes
//!   from the node name ([`slugs::candidates`]): a clash with a rule or with another app picks
//!   the next free slug from the name; the name's own slug, when the tenant used it before for
//!   another app that is gone, is `409 conflict` (hint `slug_retired`), unless a person who is a
//!   member of the tenant with `manage` on the parent sets `reuse_retired_address` (card ADDR-1,
//!   [`addresses`]; agents get `403 user_required`). The tenant slug is fixed the first
//!   time an app is made, and never changes: a team tenant's comes from its name, a personal
//!   tenant's is neutral and random ([`slugs::personal`], decision 0008-1).
//! - The owner (or an admin) of a personal tenant may choose its slug before it is fixed
//!   ([`AppService::choose_tenant_slug`], `updateTenant` with `app_slug`). People only.
//! - `getApp`, `listAppDeployments`, `getAppDeployment` need `view`; a node that is not a web
//!   app is `404`. Stage messages and the check result need `edit` (they can quote log lines),
//!   as does `closed_to_public` of a migration (it names tables and routines of the database);
//!   previews are listed in `App.previews` only for callers with `edit`.
//! - `updateAppSettings` needs `manage`, then the rules of [`settings::apply`].
//! - Every write records the actor pair (`Context.actor`); `updateAppSettings` writes
//!   `app.settings_changed` in the transaction of the change.

pub mod manifest;
pub mod plan;
pub mod provider;
pub mod settings;
pub mod slugs;
pub mod static_gc;
pub mod static_site;
pub mod store;

pub mod addresses;
pub mod apis;
pub mod approvals;
pub mod archive;
pub mod bindings;
pub mod call_rates;
pub mod changes;
pub mod check;
pub mod deployments;
pub mod domains;
pub mod events;
pub mod image_gc;
pub mod image_heal;
pub mod jobs;
pub mod keeper;
pub mod key_files;
pub mod limits;
pub mod renewal;
pub mod roles;
pub mod rollback;
pub mod run_gate;
pub mod runtime_api;
pub mod runtime_tokens;
pub mod sandboxes;
pub mod secrets;
pub mod stops;
mod sweep_lease;
pub mod workload_tokens;

#[cfg(test)]
mod lifecycle_tests;
#[cfg(test)]
mod tests;

use crate::actor::{Actor, Context, PrincipalKind};
use crate::authz::{self, Authz, Role};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId, VersionId};
use crate::journal::Written;
use crate::nodes::{NewTyped, Node, NodeKind, NodeStore, OnConflict};
use crate::paging::{Page, PageRequest};
use crate::providers::store::TypedNodeStore;
use crate::providers::{CreateTypedNodeRequest, ProviderState, Source};
use crate::tenants::{MemberRole, Tenant, TenantKind, TenantStore};
use crate::usage::{UsageParts, UsageSink};
use plan::AppPlanLimits;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use settings::{AppSettings, Changer, SettingsInput};
use slugs::SlugKind;
use std::sync::Arc;
use std::time::Duration;
use store::{
    AppRow, AppStore, ApprovalChange, DeploymentRow, DeploymentState, Environment, SlugState,
    TenantAppSettings,
};
use time::OffsetDateTime;
use uuid::Uuid;

/// The node type of web apps.
pub const NODE_TYPE: &str = "webapp";
/// The provider of web apps.
pub const PROVIDER_ID: &str = "ruum.webapp";
/// The longest long poll of `wait` (`Wait.maximum` of the contract).
pub const MAX_WAIT: Duration = Duration::from_secs(30);
/// How often `updateAppSettings` reads again after a concurrent change before it answers `412`.
const UPDATE_TRIES: usize = 3;

/// The longest chain of restores [`AppService::manifest_by_person`] follows (card APP-1).
const MAX_RESTORE_CHAIN: usize = 16;

// ---------------------------------------------------------------------------- requests

/// `CreateAppRequest`.
#[derive(Clone, Debug, Deserialize)]
pub struct CreateApp {
    pub parent_id: NodeId,
    pub name: String,
    #[serde(default)]
    pub settings: Option<SettingsInput>,
    #[serde(default)]
    pub on_conflict: OnConflict,
    /// Give the app the name's own slug when this tenant used it before for an app that is
    /// gone (card ADDR-1). People only; old links and bookmarks then open the new app.
    #[serde(default)]
    pub reuse_retired_address: bool,
}

// ---------------------------------------------------------------------------- answers

/// `AppStatus`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AppStatus {
    pub state: ProviderState,
    pub reason: Option<String>,
    pub message: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

/// `AppPermissions`: what the caller may do (after an agent's scope).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct AppPermissions {
    pub use_app: bool,
    pub deploy: bool,
    pub publish: bool,
    pub read_telemetry: bool,
    pub configure: bool,
    pub share: bool,
    pub manage_roles: bool,
}

impl AppPermissions {
    /// The permissions of a caller with `role` on the app. `use` is false for an agent: a live
    /// host refuses agent tokens in step 3 (the permission table of `docs/STEP3.md`, review S1).
    pub fn of(role: Option<Role>, can_share: bool, can_manage_roles: bool, is_agent: bool) -> Self {
        let at_least = |r: Role| role.is_some_and(|m| m >= r);
        Self {
            use_app: !is_agent && at_least(Role::View),
            deploy: at_least(Role::Edit),
            publish: at_least(Role::Edit),
            read_telemetry: at_least(Role::Edit),
            configure: at_least(Role::Manage),
            share: can_share,
            manage_roles: can_share || can_manage_roles,
        }
    }
}

/// The JSON of `AppPermissions` (`use` is a Rust keyword).
#[derive(Serialize)]
struct PermissionsJson {
    #[serde(rename = "use")]
    use_app: bool,
    deploy: bool,
    publish: bool,
    read_telemetry: bool,
    configure: bool,
    share: bool,
    manage_roles: bool,
}

fn permissions_json<S: serde::Serializer>(
    p: &Option<AppPermissions>,
    s: S,
) -> std::result::Result<S::Ok, S::Error> {
    p.map(|p| PermissionsJson {
        use_app: p.use_app,
        deploy: p.deploy,
        publish: p.publish,
        read_telemetry: p.read_telemetry,
        configure: p.configure,
        share: p.share,
        manage_roles: p.manage_roles,
    })
    .serialize(s)
}

/// `AppDeployment.source`. Without `edit` on the app only `kind` has a value: `node_id` and
/// `version_id` are `null` and `files` is absent.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SourceView {
    pub kind: String,
    pub node_id: Option<NodeId>,
    pub version_id: Option<VersionId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<store::SourceFile>>,
}

/// `AppDeployment`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AppDeployment {
    pub id: Uuid,
    pub app_id: NodeId,
    pub environment: Environment,
    pub state: DeploymentState,
    pub version_id: Option<VersionId>,
    pub label: Option<String>,
    pub draft: Option<String>,
    pub source: SourceView,
    pub url: Option<String>,
    pub manifest: Option<Value>,
    /// Filled by card B-1 (resolved bindings).
    pub bindings: Vec<Value>,
    /// Filled by card W-2 (migrations at deploy).
    pub migrations: Vec<Value>,
    pub stages: Vec<Value>,
    pub check: Option<Value>,
    pub created_by: Actor,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub published_at: Option<OffsetDateTime>,
    /// Nobody can go back to this version any more (card IMAGE-LIFE).
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub reclaimed_at: Option<OffsetDateTime>,
}

/// `App`.
#[derive(Clone, Debug, Serialize)]
pub struct App {
    pub node: Node,
    pub settings: AppSettings,
    pub slug: String,
    pub url: String,
    pub status: AppStatus,
    pub live_deployment: Option<AppDeployment>,
    pub previews: Vec<AppDeployment>,
    /// What the watch of the last publish found; `null` without `edit` (card W-3s).
    pub release_watch: Option<rollback::ReleaseWatch>,
    #[serde(
        serialize_with = "permissions_json",
        skip_serializing_if = "Option::is_none"
    )]
    pub my_permissions: Option<AppPermissions>,
}

// ---------------------------------------------------------------------------- the service

/// Settings of the apps area.
#[derive(Clone, Debug)]
pub struct AppConfig {
    /// The registered domain of app origins (`ruumapps.net`; `ruumapps.localhost` on a laptop).
    pub apps_domain: String,
    /// How often a long poll looks at the store again when no change of this process woke it
    /// (a change by another server).
    pub poll_every: Duration,
    /// The longest long poll, at most [`MAX_WAIT`].
    pub max_wait: Duration,
    /// The workspace limits on running sandboxes and builds (card LIM-1, [`limits`]).
    pub limits: limits::WorkspaceLimits,
    /// Custom domains settings and feature switch (card W-5, [`domains::CustomDomainsConfig`]).
    pub custom_domains: domains::CustomDomainsConfig,
    /// Whether the sweeper also ends the previews that a server of the release before card
    /// PUBLISH-2 left in `running` (they have no lease). Off: it only counts and logs them,
    /// because their stored files go with them (the owner decides).
    pub end_old_previews: bool,
    /// Reclaim images and static files of published versions older than the live version and the
    /// last [`store::KEPT_RELEASES`] versions (`RUUM_APP_VERSION_RECLAIM`, default `false`:
    /// count-only until turned on; card IMAGE-LIFE, decision 0011-2, backlogs T-304 and W2S-4).
    pub reclaim_old_versions: bool,
    /// Erase repositories of purged apps backed by a durable purge tombstone without waiting for
    /// the ghost brake/grace (`RUUM_APP_TOMBSTONE_ERASE`, default `false`: count-only until
    /// turned on; card IMAGE-LIFE, backlog T-301).
    pub tombstone_erase: bool,
    /// Delete already-copied legacy static site objects from the blob bucket
    /// (`RUUM_STATIC_DELETE_LEGACY`, default `false`: copies and counts what it would delete
    /// until turned on; card IMAGE-LIFE, backlog I6-3D-3).
    pub delete_legacy_static: bool,
    /// Take manifests with `topics` and publish events between apps (`RUUM_APP_EVENTS`, default
    /// `false`; card R-6b3). The loop of the runtime API delivers them ([`events::delivery`], card
    /// R-6c). It may be on only when every running server is of a later release than card EVT-A: an
    /// older one publishes topics that no person saw. The runtime API has a switch of its own (`RUUM_RUNTIME_APP_EVENTS`).
    pub events: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        let apps_domain = "ruumapps.net".to_string();
        let custom_domains = domains::CustomDomainsConfig::for_apps_domain(&apps_domain);
        Self {
            apps_domain,
            poll_every: Duration::from_secs(1),
            max_wait: MAX_WAIT,
            limits: limits::WorkspaceLimits::default(),
            custom_domains,
            end_old_previews: false,
            reclaim_old_versions: false,
            tombstone_erase: false,
            delete_legacy_static: false,
            events: false,
        }
    }
}

impl AppConfig {
    /// The settings of a server: `RUUM_APPS_DOMAIN` (the same value as the gateway's setting of
    /// that name; staging: `apps.staging.ruumapps.net`), else the default `ruumapps.net`
    /// (backlog G1A-4, card I-6). The sign-in redirect to an app origin and the app addresses in
    /// answers use it, so a server and its gateway must agree. `RUUM_APPS_END_OLD_PREVIEWS=true`
    /// sets [`Self::end_old_previews`].
    pub fn from_env() -> Self {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// Reads the apps configuration using `get` (testable without mutating process env).
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        let mut c = Self::with_apps_domain(get("RUUM_APPS_DOMAIN").as_deref());
        c.custom_domains = domains::CustomDomainsConfig::from_lookup(&c.apps_domain, &get);
        c.end_old_previews = get("RUUM_APPS_END_OLD_PREVIEWS")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
        if let Some(raw) = get("RUUM_APP_VERSION_RECLAIM") {
            c.reclaim_old_versions = domains::parse_switch(&raw);
        }
        if let Some(raw) = get("RUUM_APP_TOMBSTONE_ERASE") {
            c.tombstone_erase = domains::parse_switch(&raw);
        }
        if let Some(raw) = get("RUUM_STATIC_DELETE_LEGACY") {
            c.delete_legacy_static = domains::parse_switch(&raw);
        }
        if let Some(raw) = get("RUUM_APP_EVENTS") {
            c.events = domains::parse_switch(&raw);
        }
        c
    }

    /// The settings with `domain` as the apps domain (lower case, without dots at the ends);
    /// the default when it is missing or empty.
    pub fn with_apps_domain(domain: Option<&str>) -> Self {
        let mut c = Self::default();
        if let Some(d) = domain
            .map(|d| d.trim().trim_matches('.').to_ascii_lowercase())
            .filter(|d| !d.is_empty())
        {
            c.apps_domain = d;
        }
        c.custom_domains = domains::CustomDomainsConfig::for_apps_domain(&c.apps_domain);
        c
    }
}

/// What [`AppService`] works with.
#[derive(Clone)]
pub struct AppDeps {
    pub nodes: Arc<dyn NodeStore>,
    pub authz: Arc<dyn Authz>,
    pub tenants: Arc<dyn TenantStore>,
    pub typed: Arc<dyn TypedNodeStore>,
    pub store: Arc<dyn AppStore>,
    pub provider: Arc<provider::WebAppProvider>,
    pub usage: Arc<dyn UsageSink>,
    pub config: AppConfig,
    /// Reads the source files of a deployment (with the caller's `view`).
    pub transfers: Arc<dyn crate::blobs::Transfers>,
    /// Stores the chunks of deployment archives.
    pub blobs: Arc<dyn crate::blobs::BlobStore>,
    /// The version history of source files: who wrote the app.yaml of a deployment (card
    /// APP-1, [`AppService::apply_manifest_access`]).
    pub versions: Arc<dyn crate::versions::VersionStore>,
    /// The static sites (card W-2s; G-1a reads them).
    pub sites: static_site::StaticSites,
    /// Runs the images of deployments (R-1's trait).
    pub runtime: Arc<dyn crate::runtime::RuntimeDriver>,
    /// The app role grants (card B-2, [`roles`]).
    pub roles: Arc<dyn roles::RoleStore>,
    /// The partner API keys of external app APIs (card B-3a, [`apis`]).
    pub api_keys: Arc<dyn apis::ApiKeyStore>,
    /// The custom domains store (card W-5, [`domains`]).
    pub domains: Arc<dyn domains::DomainStore>,
    /// The events between apps and their subscriptions (card R-6b).
    pub events: Arc<dyn events::EventStore>,
}

/// The parts of the apps area for [`install`].
pub struct AppParts {
    pub store: Arc<dyn AppStore>,
    /// Where the area records its meters: the sink of `metering`.
    pub usage: Arc<dyn UsageSink>,
    /// The stored usage (card I-8); [`install`] builds `services.usage` over it.
    pub metering: UsageParts,
    pub config: AppConfig,
    /// The object store of static sites: in memory by default; the server gives the S3 store
    /// of the blob store when it has one.
    pub sites: static_site::StaticSites,
    /// The runtime driver: the in-memory driver until card R-2a/I-4 give the real ones.
    pub runtime: Arc<dyn crate::runtime::RuntimeDriver>,
    pub roles: Arc<dyn roles::RoleStore>,
    /// The store of partner API keys (card B-3a, [`apis`]).
    pub api_keys: Arc<dyn apis::ApiKeyStore>,
    /// The store of the app roles of database bindings (card B-1d): the Postgres store with a
    /// pool; `None` in memory, where [`install`] builds the memory store over the memory
    /// database rows (backlog D5-9).
    pub app_roles: Option<Arc<dyn crate::databases::app_roles::AppRoleStore>>,
    /// The store of app secret values (card W-4): Postgres with a pool, memory without.
    /// [`install`] turns secrets on with it and the tenant keys of the services.
    pub secrets: Arc<dyn secrets::SecretStore>,
    /// The store of custom domains (card W-5): Postgres with a pool, memory without.
    pub domains: Arc<dyn domains::DomainStore>,
    /// The store of events between apps (card R-6b1): Postgres with a pool, memory without.
    pub events: Arc<dyn events::EventStore>,
}

/// The in-memory runtime driver, metered like the real ones (a static image runs no code and
/// records nothing).
fn memory_runtime(metering: &UsageParts) -> Arc<dyn crate::runtime::RuntimeDriver> {
    Arc::new(crate::runtime::MemoryDriver::new(
        crate::runtime::MemoryRegistry::new(),
        metering.meter.clone(),
    ))
}

/// The content stores that the apps area reads and writes through.
#[derive(Clone)]
pub struct AppContent {
    pub transfers: Arc<dyn crate::blobs::Transfers>,
    pub blobs: Arc<dyn crate::blobs::BlobStore>,
    pub versions: Arc<dyn crate::versions::VersionStore>,
}

impl AppParts {
    /// The in-memory stores (with the journal for `app.settings_changed`).
    pub fn memory(journal: Option<Arc<crate::journal::memory::MemoryJournal>>) -> Self {
        let metering = UsageParts::new(Arc::new(crate::usage::memory::MemoryUsageStore::new()));
        Self {
            roles: Arc::new(roles::memory::MemoryRoleStore::new(journal.clone())),
            api_keys: Arc::new(apis::memory::MemoryApiKeyStore::new(journal.clone())),
            secrets: Arc::new(secrets::memory::MemorySecretStore::new(journal.clone())),
            domains: Arc::new(domains::memory::MemoryDomainStore::new(journal.clone())),
            events: Arc::new(events::memory::MemoryEventStore::default()),
            store: Arc::new(store::memory::MemoryAppStore::new(journal)),
            usage: metering.sink.clone(),
            config: AppConfig::default(),
            sites: static_site::StaticSites::in_memory(),
            runtime: memory_runtime(&metering),
            metering,
            app_roles: None,
        }
    }

    /// The Postgres stores.
    pub fn postgres(pool: sqlx::PgPool) -> Self {
        let metering = UsageParts::new(Arc::new(crate::usage::postgres::PgUsageStore::new(
            pool.clone(),
        )));
        Self {
            roles: Arc::new(roles::postgres::PgRoleStore::new(pool.clone())),
            api_keys: Arc::new(apis::postgres::PgApiKeyStore::new(pool.clone())),
            secrets: Arc::new(secrets::postgres::PgSecretStore::new(pool.clone())),
            domains: Arc::new(domains::postgres::PgDomainStore::new(pool.clone())),
            app_roles: Some(Arc::new(crate::databases::app_roles::PgAppRoleStore::new(
                pool.clone(),
            ))),
            events: Arc::new(events::postgres::PgEventStore::new(pool.clone())),
            store: Arc::new(store::postgres::PgAppStore::new(pool)),
            usage: metering.sink.clone(),
            config: AppConfig::from_env(),
            sites: static_site::StaticSites::in_memory(),
            runtime: memory_runtime(&metering),
            metering,
        }
    }
}

/// Builds the provider `ruum.webapp` over the current node, tenant and typed-node stores of
/// `services`, registers it into the shared provider registry (next to `ruum.database`), and
/// puts the service into `services.apps`. Call it after the database area is installed.
pub fn install(services: &mut crate::Services, parts: AppParts) -> Result<()> {
    let app_roles = parts.app_roles.clone();
    let secret_store = parts.secrets.clone();
    let metering = parts.metering.clone();
    services.apps = build(
        services.nodes.clone(),
        services.authz.clone(),
        services.tenants.clone(),
        services.typed_nodes.clone(),
        &services.providers,
        parts,
        AppContent {
            transfers: services.transfers.clone(),
            blobs: services.blobs.clone(),
            versions: services.versions.clone(),
        },
    )?;
    services.usage = Arc::new(crate::usage::UsageService::new(
        metering,
        services.apps.clone(),
    ));
    install_database_bindings(services, app_roles);
    // App secrets (card W-4): sealed with the tenant keys of the services.
    services.apps.set_secrets(secrets::AppSecrets::new(
        secret_store,
        services.tenant_keys.clone(),
    ));
    // The rebuild of a lost image is in the tenant's audit log (card APP-HEAL).
    services.apps.set_heal_audit(services.audit.clone());
    let events = &services.apps.deps().events;
    events.set_audit(services.audit.clone());
    Ok(())
}

/// Turns on the database bindings of `services.apps` (card B-1d) over the database area of
/// `services` (its service, store and engines) and `store`, the store of the app roles (`None`:
/// the memory store over the database rows, backlog D5-9). [`install`] calls it; the in-memory
/// services of the tests call it themselves. Without it a database binding answers `409
/// bindings_not_ready` (fail closed).
pub fn install_database_bindings(
    services: &crate::Services,
    store: Option<Arc<dyn crate::databases::app_roles::AppRoleStore>>,
) {
    let databases = services.databases.clone();
    let rows = databases.deps().store.clone();
    let store = store.unwrap_or_else(|| {
        Arc::new(crate::databases::app_roles::MemoryAppRoleStore::with_databases(rows.clone()))
    });
    let roles = Arc::new(crate::databases::app_roles::AppRoles::new(
        store,
        rows,
        services.database_engines.clone(),
    ));
    services
        .apps
        .set_database_bindings(Arc::new(bindings::database::DatabaseBindings::new(
            roles, databases,
        )));
}

/// The service and its provider, registered into `registry`.
pub fn build(
    nodes: Arc<dyn NodeStore>,
    authz: Arc<dyn Authz>,
    tenants: Arc<dyn TenantStore>,
    typed: Arc<dyn TypedNodeStore>,
    registry: &crate::providers::ProviderRegistry,
    parts: AppParts,
    content: AppContent,
) -> Result<Arc<AppService>> {
    let platform: Arc<dyn crate::providers::PlatformApi> =
        Arc::new(crate::providers::store::StoreReports::new(
            typed.clone(),
            Arc::new(provider::NoPlatformCalls),
        ));
    let provider = Arc::new(provider::WebAppProvider::new(
        parts.store.clone(),
        typed.clone(),
        platform,
    ));
    registry.register_shared(provider.clone())?;
    // The app store knows the trash and the state of an app (card TRASHSTOP).
    parts.store.set_tree(nodes.clone(), typed.clone());
    let service = Arc::new(AppService::new(AppDeps {
        nodes,
        authz,
        tenants,
        typed,
        store: parts.store,
        provider,
        usage: parts.usage,
        config: parts.config,
        transfers: content.transfers,
        blobs: content.blobs,
        versions: content.versions,
        sites: parts.sites,
        runtime: parts.runtime,
        roles: parts.roles,
        api_keys: parts.api_keys,
        domains: parts.domains,
        events: parts.events.clone(),
    }));
    // Lost images of releases are rebuilt in the background (card APP-HEAL).
    service.bind_heals();
    // The trash and the purge stop the instances of the app, before any row goes (card TRASHSTOP).
    // First: the rows say what runs.
    let stops = Arc::new(stops::StopHook::new(
        service.deps.store.clone(),
        service.deps.runtime.clone(),
    ));
    service.deps.provider.add_purge_hook(stops.clone());
    service.deps.provider.add_lifecycle_hook(stops);
    // The active flags of app roles follow the live manifest, and a purge deletes the role
    // grants before the app rows (card B-2).
    service.add_live_hook(Arc::new(service.active_roles()));
    service
        .deps
        .provider
        .add_purge_hook(Arc::new(service.role_purge()));
    // A purge deletes the app's partner API keys before the app rows (card B-3a).
    service
        .deps
        .provider
        .add_purge_hook(Arc::new(service.api_key_purge()));
    // A purge deletes the app's site indexes and the file objects only it used (W2S-1).
    service
        .deps
        .provider
        .add_purge_hook(Arc::new(service.static_purge()));
    // A purge deletes the app's images from the registry (card REG-CAP).
    service
        .deps
        .provider
        .add_purge_hook(Arc::new(service.image_purge()));
    // A trash ends the app's bindings, a purge deletes their rows and tuples (card B-1).
    let bindings = Arc::new(service.binding_hooks());
    service.deps.provider.add_purge_hook(bindings.clone());
    service.deps.provider.add_lifecycle_hook(bindings);
    // A purge deletes the app's custom domains (card W-5).
    service
        .deps
        .provider
        .add_purge_hook(Arc::new(domains::DomainPurge(service.deps.domains.clone())));
    // A member or guest who leaves loses the app role grants (backlog S-43), and verified-email
    // sign-ins and accepted invitations bind email role grants (backlog S-44). The in-memory
    // role store also uses the tenant store to lock membership checks (backlog S-53), and the
    // node store to know the trash.
    let nodes = service.deps.nodes.clone();
    service
        .deps
        .roles
        .set_stores(service.deps.tenants.clone(), nodes);
    service
        .deps
        .tenants
        .set_app_role_cleanup(Arc::new(service.role_member_cleanup()));
    // A server without Postgres has no trigger that takes a removed member out of the events.
    service
        .deps
        .tenants
        .set_event_cleanup(Arc::new(events::EventPeople(parts.events.clone())));
    // A purge deletes the app's events, subscriptions and deliveries (card R-6b1).
    service
        .deps
        .provider
        .add_purge_hook(Arc::new(events::EventPurge(parts.events)));
    // A copy of an app counts against the plan's app count (card LIMITS-3, T-319).
    let admission: std::sync::Weak<AppService> = Arc::downgrade(&service);
    registry.set_copy_admission(NODE_TYPE, admission);
    Ok(service)
}

/// `403 plan_limit_reached` when `adding` more apps on top of `used` go over the app count of
/// `plan` (a create adds one, a copy each app it copies, card LIMITS-3).
fn apps_room(plan: crate::tenants::Plan, used: u32, adding: u32) -> Result<()> {
    match AppPlanLimits::of(plan).apps {
        Some(max) if used.saturating_add(adding) > max => {
            let message = if adding == 1 {
                format!("the plan allows {max} app(s); the space has {used}")
            } else {
                format!(
                    "the plan allows {max} app(s); the space has {used} and the copy makes {adding}"
                )
            };
            Err(Error::Api(
                ApiError::new(ErrorCode::PlanLimitReached, message)
                    .with_hint("delete an app or move to a larger plan"),
            ))
        }
        _ => Ok(()),
    }
}

/// The app count of copies (card LIMITS-3, `providers::hooks`): each copied app is a new app.
#[async_trait::async_trait]
impl crate::providers::hooks::CopyAdmission for AppService {
    async fn admit_copies(
        &self,
        ctx: &Context,
        plan: crate::tenants::Plan,
        sources: &[Node],
    ) -> Result<()> {
        let adding = u32::try_from(sources.len()).unwrap_or(u32::MAX);
        let used = self.plan_count(ctx.tenant).await?;
        apps_room(plan, used, adding)
    }
}

/// `createApp`, `getApp`, `updateAppSettings`, `listAppDeployments`, `getAppDeployment`.
pub struct AppService {
    deps: AppDeps,
    /// Wakes the long polls of this process when a deployment changes.
    changed: tokio::sync::Notify,
    /// The hooks called when the live deployment changes (card B-2; empty by default).
    hooks: std::sync::RwLock<Vec<Arc<dyn deployments::LiveReleaseHook>>>,
    /// Told after each release that replaced a live deployment (card LR-4; none by default).
    sandbox_release: std::sync::RwLock<Option<Arc<dyn deployments::SandboxReleaseNotice>>>,
    /// Where a deployment writes the suggestions of its `telemetry-privacy.yaml` (card O-2;
    /// set by `telemetry::query::install`, none by default: the file is still checked).
    privacy: std::sync::RwLock<Option<Arc<dyn crate::telemetry::classes::PrivacySuggestions>>>,
    /// The deployment slots of this process (Kimi W-2s run 10b, 2).
    deploy_slots: deployments::DeploySlots,
    /// The live-switch locks of this process, one per app (Kimi W-2s run 10b, 1); the store's
    /// lock serializes the processes.
    live_locks: Arc<deployments::LiveLocks>,
    /// The publishes and the stages of previews that run in this process (card PUBLISH-2).
    background: Arc<deployments::runs::Background>,
    /// Who tells the owner about the migrations of a release that was cut off (card PUBLISH-2).
    cut_notice: std::sync::RwLock<Option<Arc<dyn deployments::runs::CutReleaseNotice>>>,
    /// The site locks of this process, one per tenant (backlog W2S-1); the store's lock
    /// serializes the processes.
    site_locks: static_gc::SiteLocks,
    /// The database bindings (card B-1d), once [`install_database_bindings`] ran; shared with
    /// the binding hooks.
    db_bindings: bindings::database::DbSlot,
    /// The builder and the settings of node22 deployments (card I6-13), once
    /// [`AppService::set_node22`] ran; without them a node22 manifest is `runtime_not_ready`.
    node22: std::sync::RwLock<Option<Arc<deployments::node22::Node22>>>,
    /// See [`AppService::set_run_gate`].
    run_gate: std::sync::RwLock<Option<run_gate::RunGate>>,
    /// The registry of app images with its limits (card REG-CAP), once
    /// [`AppService::set_image_registry`] ran; without it no image quota is checked and no
    /// image is swept.
    images: std::sync::RwLock<Option<Arc<image_gc::Images>>>,
    /// The apps may have images in a registry (card REG-CAP, `image_gc`).
    images_required: std::sync::atomic::AtomicBool,
    /// The rebuilds of lost app images (card APP-HEAL, `image_heal`).
    heals: image_heal::Heals,
    /// The secret store and the tenant keys (card W-4), once [`AppService::set_secrets`] ran;
    /// without them a manifest with `secrets` is `secrets_not_ready`.
    secrets: std::sync::RwLock<Option<Arc<secrets::AppSecrets>>>,
    /// In-process throttle for partner API key `last_used_at` updates (card B-3a).
    pub(crate) api_key_touches: apis::LastUsedThrottle,
    /// Runtime switch for custom domains (card W-5; initialized from `config.custom_domains.enabled`).
    custom_domains_enabled: std::sync::atomic::AtomicBool,
    /// Reclaim images and static files of old published versions (`RUUM_APP_VERSION_RECLAIM`,
    /// default `false`; card IMAGE-LIFE).
    reclaim_old_versions: std::sync::atomic::AtomicBool,
    /// Erase tombstoned purged-app repositories without waiting for the ghost brake/grace
    /// (`RUUM_APP_TOMBSTONE_ERASE`, default `false`; card IMAGE-LIFE, backlog T-301).
    tombstone_erase: std::sync::atomic::AtomicBool,
    /// Delete already-copied legacy static site objects from the blob bucket
    /// (`RUUM_STATIC_DELETE_LEGACY`, default `false`; card IMAGE-LIFE, backlog I6-3D-3).
    delete_legacy_static: std::sync::atomic::AtomicBool,
    /// The server runs scheduled jobs (card R-5); without it a manifest with `jobs` is
    /// `runtime_not_ready`.
    jobs_enabled: std::sync::atomic::AtomicBool,
    /// The server takes manifests with `topics` and publishes events ([`AppConfig::events`]).
    events_enabled: std::sync::atomic::AtomicBool,
    /// A keeper runs in this server, so it takes manifests with `resources.min_instances: 1` (card LR-5b).
    always_on: std::sync::atomic::AtomicBool,
    /// The start check after a publish (`RUUM_APP_START_CHECK`, off by default; card W-3f1).
    start_checks: rollback::check::StartChecks,
    /// The DNS resolver used by the custom-domain verifier (card W-5).
    domain_resolver: std::sync::RwLock<Arc<dyn domains::resolver::DomainResolver>>,
    /// A storage limit for every tenant instead of the plan's (the tests of the static quota).
    #[cfg(test)]
    storage_limit_override: std::sync::Mutex<Option<i64>>,
    /// A page size of the purge of static sites instead of `static_site::DELETE_BATCH` (the
    /// tests of the purge at scale, backlog W2S-4).
    #[cfg(test)]
    purge_page_override: std::sync::Mutex<Option<u32>>,
    /// A time limit of the automatic release instead of
    /// [`rollback::AUTO_RELEASE_TIMEOUT`] (the tests of a release that never ends).
    #[cfg(test)]
    auto_release_timeout_override: std::sync::Mutex<Option<std::time::Duration>>,
    /// The times of a preview's lease instead of the default ones (the tests of a lost lease).
    #[cfg(test)]
    pub(crate) lease_times_override: std::sync::Mutex<Option<deployments::runs::LeaseTimes>>,
    /// Stops the next stage `bindings` before it writes anything (card PUBLISH-2).
    #[cfg(test)]
    pub(crate) pause_bindings_stage: std::sync::Mutex<Option<Arc<bindings::database::Pause>>>,
    /// Stops the next deploy, publish, restore of a version or decision after its first read of the app (card
    /// PUBLISH-2).
    #[cfg(test)]
    pub(crate) pause_after_entry: std::sync::Mutex<Option<Arc<bindings::database::Pause>>>,
}

/// Share-link bearers call no app operation (`403 user_required`).
fn refuse_share_link(ctx: &Context) -> Result<()> {
    if ctx.actor.actor.kind == PrincipalKind::ShareLink {
        Err(Error::user_required())
    } else {
        Ok(())
    }
}

/// An agent whose scope (`max_role`) is below `edit` gets `403 permission_denied` from
/// `createApp`, like any caller without `edit` on the folder (T-4a case
/// `an_agent_creates_apps_with_its_user_right_and_scope`). Both codes are 403 in the contract;
/// a `404` (outside the scope) stays a `404`.
fn scope_as_permission(e: Error) -> Error {
    match e {
        Error::Api(a) if a.code == ErrorCode::ScopeExceeded => Error::Api(
            ApiError::new(
                ErrorCode::PermissionDenied,
                "the agent's scope does not allow creating an app here",
            )
            .with_hint("ask the user to widen the agent's scope to edit, or to do it themselves"),
        ),
        other => other,
    }
}

fn not_an_app() -> Error {
    Error::not_found("app")
}

/// The provisional settings of a tenant that has no app yet (nothing is stored by a read). A
/// personal tenant shows a neutral random slug, never one from its name.
fn provisional_tenant(tenant: &Tenant) -> TenantAppSettings {
    TenantAppSettings {
        tenant_id: tenant.id,
        slug: tenant_slug_candidates(tenant, 1)
            .pop()
            .unwrap_or_else(slugs::personal),
        public_apps_approved: false,
        custom_domains_approved: false,
    }
}

/// The candidates of a tenant's slug: neutral random slugs for a personal tenant, the slug of
/// the name and then random suffixes for a team tenant (decision 0008-1).
fn tenant_slug_candidates(tenant: &Tenant, n: usize) -> Vec<String> {
    match tenant.kind {
        TenantKind::Personal => slugs::personal_candidates(n),
        TenantKind::Team => slugs::tenant_candidates(&tenant.name, n),
    }
}

/// `409 conflict`, hint `app_slug_fixed`: the tenant's slug is fixed already.
fn tenant_slug_fixed() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "the address of this space's apps is fixed already and never changes",
        )
        .with_hint("app_slug_fixed"),
    )
}

/// `409 conflict`, hint `app_slug_taken`: another space has or had the slug.
fn tenant_slug_taken() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "this address is taken; an address used once is never given again",
        )
        .with_hint("app_slug_taken"),
    )
}

impl AppService {
    pub fn new(deps: AppDeps) -> Self {
        let custom_domains_enabled =
            std::sync::atomic::AtomicBool::new(deps.config.custom_domains.enabled);
        let reclaim_old_versions =
            std::sync::atomic::AtomicBool::new(deps.config.reclaim_old_versions);
        let tombstone_erase = std::sync::atomic::AtomicBool::new(deps.config.tombstone_erase);
        let delete_legacy_static =
            std::sync::atomic::AtomicBool::new(deps.config.delete_legacy_static);
        let events_enabled = std::sync::atomic::AtomicBool::new(deps.config.events);
        Self {
            deps,
            changed: tokio::sync::Notify::new(),
            hooks: std::sync::RwLock::new(Vec::new()),
            sandbox_release: std::sync::RwLock::new(None),
            privacy: std::sync::RwLock::new(None),
            deploy_slots: deployments::DeploySlots::new(
                deployments::TENANT_DEPLOYS,
                deployments::GLOBAL_DEPLOYS,
                deployments::DEPLOY_SLOT_WAIT,
            ),
            live_locks: Default::default(),
            background: Default::default(),
            cut_notice: Default::default(),
            site_locks: static_gc::SiteLocks::default(),
            db_bindings: Default::default(),
            node22: std::sync::RwLock::new(None),
            run_gate: std::sync::RwLock::new(None),
            images: std::sync::RwLock::new(None),
            images_required: std::sync::atomic::AtomicBool::new(false),
            heals: image_heal::Heals::default(),
            secrets: std::sync::RwLock::new(None),
            api_key_touches: apis::LastUsedThrottle::default(),
            custom_domains_enabled,
            reclaim_old_versions,
            tombstone_erase,
            delete_legacy_static,
            jobs_enabled: std::sync::atomic::AtomicBool::new(false),
            events_enabled,
            always_on: std::sync::atomic::AtomicBool::new(false),
            start_checks: Default::default(),
            domain_resolver: std::sync::RwLock::new(Arc::new(
                domains::resolver::MemoryDomainResolver::new(),
            )),
            #[cfg(test)]
            storage_limit_override: std::sync::Mutex::new(None),
            #[cfg(test)]
            purge_page_override: std::sync::Mutex::new(None),
            #[cfg(test)]
            auto_release_timeout_override: std::sync::Mutex::new(None),
            #[cfg(test)]
            lease_times_override: std::sync::Mutex::new(None),
            #[cfg(test)]
            pause_bindings_stage: std::sync::Mutex::new(None),
            #[cfg(test)]
            pause_after_entry: std::sync::Mutex::new(None),
        }
    }

    /// The time limit of an automatic release up to its final write
    /// ([`rollback::AUTO_RELEASE_TIMEOUT`]).
    pub(crate) fn auto_release_timeout(&self) -> std::time::Duration {
        #[cfg(test)]
        if let Some(limit) = *self
            .auto_release_timeout_override
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            return limit;
        }
        rollback::AUTO_RELEASE_TIMEOUT
    }

    /// Sets the time limit of an automatic release (tests; `None`: the default).
    #[cfg(test)]
    pub(crate) fn set_auto_release_timeout(&self, limit: Option<std::time::Duration>) {
        *self
            .auto_release_timeout_override
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = limit;
    }

    /// The custom domains store (card W-5).
    pub fn domains(&self) -> &Arc<dyn domains::DomainStore> {
        &self.deps.domains
    }

    /// Whether custom domains are enabled by the server switch (`RUUM_APPS_CUSTOM_DOMAINS`).
    pub fn custom_domains_enabled(&self) -> bool {
        self.custom_domains_enabled
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Overrides the server switch for custom domains (used by testkit suites and unit tests).
    pub fn set_custom_domains_enabled(&self, enabled: bool) {
        self.custom_domains_enabled
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether old published versions beyond the retention window are reclaimed
    /// (`RUUM_APP_VERSION_RECLAIM`, default `false`; card IMAGE-LIFE).
    pub fn reclaim_old_versions(&self) -> bool {
        self.reclaim_old_versions
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Overrides the server switch for old-version reclamation (tests).
    pub fn set_reclaim_old_versions(&self, enabled: bool) {
        self.reclaim_old_versions
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether tombstoned purged-app repositories are erased without waiting for the ghost
    /// brake/grace (`RUUM_APP_TOMBSTONE_ERASE`, default `false`; backlog T-301).
    pub fn tombstone_erase(&self) -> bool {
        self.tombstone_erase
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Overrides the server switch for tombstone-backed erasure (tests).
    pub fn set_tombstone_erase(&self, enabled: bool) {
        self.tombstone_erase
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether already-copied legacy static site objects are deleted from the blob bucket
    /// (`RUUM_STATIC_DELETE_LEGACY`, default `false`; backlog I6-3D-3).
    pub fn delete_legacy_static(&self) -> bool {
        self.delete_legacy_static
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Overrides the server switch for legacy static site deletion (tests).
    pub fn set_delete_legacy_static(&self, enabled: bool) {
        self.delete_legacy_static
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether the server runs scheduled jobs (card R-5).
    pub fn jobs_enabled(&self) -> bool {
        self.jobs_enabled.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Accepts manifests with `jobs` (card R-5): set together with [`crate::Services::app_jobs`]
    /// ([`crate::Services::set_app_jobs`]).
    pub(crate) fn enable_jobs(&self) {
        self.jobs_enabled
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether the server takes manifests whose `events` APIs have `topics` (card EVT-A) and
    /// publishes events ([`AppConfig::events`]).
    pub fn events_enabled(&self) -> bool {
        self.events_enabled
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Turns events on or off (tests; a server has [`AppConfig::events`]).
    pub fn set_events_enabled(&self, enabled: bool) {
        self.events_enabled
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether this server keeps always-on apps running (card LR-5b).
    pub fn always_on_enabled(&self) -> bool {
        self.always_on.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Takes manifests that ask to be always on, and turns their limit and their kept place on in the
    /// store ([`store::AppStore::set_always_on`]). Only for a server that runs a [`keeper::Keeper`].
    pub fn set_always_on(self: &Arc<Self>, enabled: bool) {
        self.deps
            .store
            .set_always_on(enabled.then(|| self.always_on_plans()));
        self.always_on
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
    }

    /// Turns the start check after a publish on or off (card W-3f1, [`rollback::check`]).
    pub fn set_start_checks(&self, enabled: bool) {
        self.start_checks.set(enabled);
    }

    /// Sets the [`domains::resolver::DomainResolver`] used by the custom-domain verifier.
    pub fn set_domain_resolver(&self, resolver: Arc<dyn domains::resolver::DomainResolver>) {
        *self
            .domain_resolver
            .write()
            .unwrap_or_else(|e| e.into_inner()) = resolver;
    }

    /// The current [`domains::resolver::DomainResolver`].
    pub fn domain_resolver(&self) -> Arc<dyn domains::resolver::DomainResolver> {
        self.domain_resolver
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Registers a hook that is called on every change of a live deployment (see
    /// [`deployments::LiveReleaseHook`]).
    pub fn add_live_hook(&self, hook: Arc<dyn deployments::LiveReleaseHook>) {
        self.hooks.write().expect("hook lock").push(hook);
    }

    /// Sets who is told after a release that replaced a live deployment (card LR-4).
    pub fn set_sandbox_release_notice(&self, notice: Arc<dyn deployments::SandboxReleaseNotice>) {
        *self
            .sandbox_release
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(notice);
    }

    fn sandbox_release_notice(&self) -> Option<Arc<dyn deployments::SandboxReleaseNotice>> {
        self.sandbox_release
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Turns on the database bindings (card B-1d; [`install_database_bindings`]).
    /// The database area gets the app roles too: a class that becomes stricter ends the roles on the
    /// masked branches that it makes outdated (card MAIL-1).
    pub fn set_database_bindings(&self, db: Arc<bindings::database::DatabaseBindings>) {
        db.databases.set_app_roles(db.roles.clone());
        *self.db_bindings.write().unwrap_or_else(|e| e.into_inner()) = Some(db);
    }

    /// Turns on node22 deployments (card I6-13): the builder that makes their images and the
    /// settings of their builds and instances. The runtime driver of the area must run the
    /// images this builder pushes (the server wires both from the same registry).
    pub fn set_node22(&self, node22: deployments::node22::Node22) {
        *self.node22.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(node22));
    }

    /// Sets the rule that the start of a preview and the start before a release ask
    /// ([`run_gate::RunGate`]), with the usage caps of the server.
    pub fn set_run_gate(&self, gate: run_gate::RunGate) {
        *self.run_gate.write().unwrap_or_else(|e| e.into_inner()) = Some(gate);
    }

    /// The rule of [`Self::set_run_gate`]; without it, the same rule with no usage caps.
    pub(crate) fn run_gate(&self) -> run_gate::RunGate {
        self.run_gate
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_else(|| {
                run_gate::RunGate::new(self.deps.store.clone(), Arc::new(|_, _| false))
            })
    }

    /// The node22 builder and settings, when node22 deployments are on.
    pub(crate) fn node22(&self) -> Option<Arc<deployments::node22::Node22>> {
        self.node22
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The database bindings, when they are on.
    pub fn database_bindings(&self) -> Option<Arc<bindings::database::DatabaseBindings>> {
        self.db_bindings
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Sets where deployments write the suggestions of `telemetry-privacy.yaml` (card O-2).
    pub fn set_privacy_suggestions(
        &self,
        sink: Arc<dyn crate::telemetry::classes::PrivacySuggestions>,
    ) {
        *self.privacy.write().unwrap_or_else(|e| e.into_inner()) = Some(sink);
    }

    /// Where deployments write the suggestions of `telemetry-privacy.yaml`, if set.
    pub(crate) fn privacy_suggestions(
        &self,
    ) -> Option<Arc<dyn crate::telemetry::classes::PrivacySuggestions>> {
        self.privacy
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The registered live hooks.
    pub(crate) fn live_hooks(&self) -> Vec<Arc<dyn deployments::LiveReleaseHook>> {
        self.hooks.read().expect("hook lock").clone()
    }

    pub fn deps(&self) -> &AppDeps {
        &self.deps
    }

    /// The store (for the fixtures and the later cards of the area).
    pub fn store(&self) -> &Arc<dyn AppStore> {
        &self.deps.store
    }

    /// The static sites of the area (the gateway reads them, card G-1a).
    pub fn sites(&self) -> &static_site::StaticSites {
        &self.deps.sites
    }

    /// The meter sink of the area.
    pub fn usage(&self) -> &Arc<dyn UsageSink> {
        &self.deps.usage
    }

    /// The candidates of a tenant's slug ([`tenant_slug_candidates`]).
    async fn tenant_candidates(&self, tenant: TenantId) -> Result<Vec<String>> {
        let t = self.deps.tenants.find(tenant).await?;
        Ok(tenant_slug_candidates(&t, 30))
    }

    /// Chooses the slug of a personal tenant before it is fixed (`updateTenant` with
    /// `app_slug`; decision 0008-1). People only (`user_required`), with the tenant role `admin`
    /// or `owner`. A team tenant takes its slug from its name (`422`). The slug follows the rules
    /// of [`slugs::check`] (`422`, hint `/app_slug`). When the tenant's slug is fixed already,
    /// the same slug answers the settings again and another one is `409`, hint
    /// `app_slug_fixed`. A slug that another tenant has or had is `409`, hint `app_slug_taken`.
    /// The slug is then fixed for good, like one given with the first app.
    ///
    /// The `bool` is `true` when this call fixed the slug (a new settings row), and `false` for
    /// the same slug again. The caller records the audit entry of a new choice.
    pub async fn choose_tenant_slug(
        &self,
        ctx: &Context,
        slug: &str,
    ) -> Result<(TenantAppSettings, bool)> {
        refuse_share_link(ctx)?;
        let user = crate::actor::require_user_actor(ctx)?;
        crate::tenants::rules::require_role(
            self.deps.tenants.role_of(ctx.tenant, user).await?,
            MemberRole::Admin,
        )?;
        let tenant = self.deps.tenants.find(ctx.tenant).await?;
        if tenant.kind != TenantKind::Personal {
            return Err(Error::Api(
                ApiError::new(
                    ErrorCode::ValidationFailed,
                    "only a personal space chooses the address of its apps; a team space's \
                     address comes from its name",
                )
                .with_hint("/app_slug"),
            ));
        }
        slugs::check(slug, SlugKind::Tenant)
            .map_err(|p| slugs::invalid("/app_slug", p, SlugKind::Tenant))?;
        let store = &self.deps.store;
        if let Some(t) = store.tenant_settings(ctx.tenant).await? {
            return if t.slug == slug {
                Ok((t, false))
            } else {
                Err(tenant_slug_fixed())
            };
        }
        match store
            .ensure_tenant_settings(ctx.tenant, &[slug.to_string()])
            .await
        {
            Ok(t) if t.slug == slug => Ok((t, true)),
            // Another request fixed the slug first.
            Ok(_) => Err(tenant_slug_fixed()),
            Err(Error::Api(e)) if e.code == ErrorCode::Conflict => Err(tenant_slug_taken()),
            Err(e) => Err(e),
        }
    }

    /// The apps-domain settings of a tenant, made when missing.
    pub async fn ensure_tenant(&self, tenant: TenantId) -> Result<TenantAppSettings> {
        if let Some(t) = self.deps.store.tenant_settings(tenant).await? {
            return Ok(t);
        }
        let c = self.tenant_candidates(tenant).await?;
        self.deps.store.ensure_tenant_settings(tenant, &c).await
    }

    /// Sets the platform admin's approvals of a tenant (the admin console of card C-4; the
    /// fixtures). Not an API operation: the caller is the platform.
    pub async fn set_tenant_approval(
        &self,
        tenant: TenantId,
        change: ApprovalChange,
    ) -> Result<TenantAppSettings> {
        let c = self.tenant_candidates(tenant).await?;
        self.deps.store.set_approval(tenant, &c, change).await
    }

    /// [`AppService::set_tenant_approval`] of the platform admin console (card ADMIN-1, in
    /// [`crate::admin`]): the change and `entry` in the tenant of `ctx`, together (one
    /// transaction in Postgres; [`AppStore::set_approval_audited`]).
    pub async fn set_tenant_approval_audited(
        &self,
        change: ApprovalChange,
        ctx: &Context,
        entry: crate::audit::NewAuditEntry,
        audit: &dyn crate::audit::AuditLog,
    ) -> Result<TenantAppSettings> {
        let c = self.tenant_candidates(ctx.tenant).await?;
        self.deps
            .store
            .set_approval_audited(&c, change, ctx, entry, audit)
            .await
    }

    /// Sets the state of a deployment and wakes the long polls (the stages of card W-2).
    pub async fn set_deployment_state(
        &self,
        tenant: TenantId,
        id: Uuid,
        state: DeploymentState,
    ) -> Result<bool> {
        let done = self
            .deps
            .store
            .set_deployment_state(tenant, id, state)
            .await?;
        self.changed.notify_waiters();
        Ok(done)
    }

    /// Wakes the long polls of this process (after a store write of another card).
    pub fn notify_changed(&self) {
        self.changed.notify_waiters();
    }

    /// The tenant role of the caller's effective user.
    async fn tenant_role(&self, ctx: &Context) -> Result<Option<MemberRole>> {
        match ctx.actor.effective_user() {
            Some(u) => self.deps.tenants.role_of(ctx.tenant, u).await,
            None => Ok(None),
        }
    }

    /// A guest, or an agent of a guest, makes no app while the tenant policy is false.
    async fn check_guest_policy(&self, ctx: &Context, role: Option<MemberRole>) -> Result<()> {
        if matches!(
            role,
            Some(MemberRole::Member | MemberRole::Admin | MemberRole::Owner)
        ) {
            return Ok(());
        }
        let tenant = self.deps.tenants.find(ctx.tenant).await?;
        if tenant.policy.guests_create_resources {
            Ok(())
        } else {
            Err(crate::providers::hooks::guests_may_not_create(NODE_TYPE))
        }
    }

    /// Takes the limit lock of the tenant and refuses a new app over the plan's count
    /// (`plan_limit_reached`). The caller holds the returned lock until its app row is written,
    /// so another new app or a plan change waits (card PLAN-2, T-314).
    async fn check_plan(&self, tenant: TenantId) -> Result<crate::tenants::LimitHold> {
        let hold = self.deps.tenants.hold_limits(tenant).await?;
        let used = self.plan_count(tenant).await?;
        apps_room(hold.plan, used, 1)?;
        Ok(hold)
    }

    /// The apps of the tenant for the plan's app count (`createApp`, `copyNode`, a plan
    /// change): the `webapp` typed nodes that are not deleted, which include copies whose app
    /// row the `copied` hook has not written yet (card LIMITS-3, T-319), and at least the app
    /// rows (a row stays until the `purged` hook of its purged node has run).
    pub async fn plan_count(&self, tenant: TenantId) -> Result<u32> {
        let rows = self.deps.store.count_apps(tenant).await?;
        let nodes = self.deps.typed.count_live(tenant, NODE_TYPE).await?;
        Ok(rows.max(nodes))
    }

    /// What `slug` is for the app node `node`. A slug held by the app row of a purged node is
    /// retired at once: the row goes only when the provider's `purged` delivery runs, which is
    /// asynchronous, and a new app must not get `-2` in that window (review W-2s, 1). The node
    /// lookup has no permission check (`NodeStore::ancestors`): it only tells whether the node
    /// still exists in the tenant, trashed or not, and the answer names no node.
    async fn slug_state(&self, ctx: &Context, slug: &str, node: NodeId) -> Result<SlugState> {
        let state = self.deps.store.slug_state(ctx.tenant, slug, node).await?;
        if let SlugState::InUse(holder) = state {
            match self.deps.nodes.ancestors(ctx, holder).await {
                Ok(_) => {}
                Err(Error::Api(e)) if e.code == ErrorCode::NotFound => {
                    return Ok(SlugState::Retired);
                }
                Err(e) => return Err(e),
            }
        }
        Ok(state)
    }

    /// The slug of a new app: see the module docs. Reads only. With `reuse` (card ADDR-1) the
    /// name's own slug, when this tenant used it before for an app that is gone, is given
    /// again; without it, that slug is `409 conflict` (hint `slug_retired`).
    async fn pick_slug(
        &self,
        ctx: &Context,
        name: &str,
        node: NodeId,
        reuse: bool,
    ) -> Result<Picked> {
        let own = slugs::from_name(name, slugs::APP_MAX);
        if slugs::is_valid(&own, SlugKind::App)
            && self.slug_state(ctx, &own, node).await? == SlugState::Retired
        {
            if reuse {
                return Ok(Picked::Reuse(own));
            }
            return Err(self.retired_error(ctx, &own).await);
        }
        let mut free = Vec::new();
        for c in slugs::candidates_with_spares(name, SlugKind::App, 50, 20) {
            if self.slug_state(ctx, &c, node).await? == SlugState::Free {
                free.push(c);
                if free.len() >= 5 {
                    break;
                }
            }
        }
        if free.is_empty() {
            return Err(store::no_free_slug());
        }
        Ok(Picked::Free(free))
    }

    /// `409 conflict`, hint `slug_retired`, for the former address `slug` of the tenant, with
    /// `details.slug` and, for a person who is a member of the tenant (not a guest, not an
    /// agent), `details.used_by_name`: the name of the deleted app that had it, when recorded.
    /// Every member gets it, also one with a lower content role (decision 0003-1): a member of
    /// any content role views the whole team tree (`team_viewer` in `schema.zed`; there are no
    /// folders hidden from members), so the name was visible to them while the app existed.
    async fn retired_error(&self, ctx: &Context, slug: &str) -> Error {
        let mut details = serde_json::json!({ "slug": slug });
        let member = !ctx.actor.is_agent()
            && matches!(
                self.tenant_role(ctx).await,
                Ok(Some(
                    MemberRole::Member | MemberRole::Admin | MemberRole::Owner
                ))
            );
        if member
            && let Ok(Some(r)) = self.deps.store.retired_slug(ctx.tenant, slug).await
            && let Some(name) = r.app_name
        {
            details["used_by_name"] = Value::String(name);
        }
        match slugs::retired() {
            Error::Api(e) => Error::Api(e.with_details(details)),
            other => other,
        }
    }

    /// Who may give a former address again (card ADDR-1): a person (agents and share links get
    /// `403 user_required`; the person's decision of 2026-12-05 item 1 says a person of the
    /// space chooses it) who is a member, admin or owner of the tenant (a guest gets `403`).
    async fn check_reuse(&self, ctx: &Context) -> Result<()> {
        if crate::actor::require_user_actor(ctx).is_err() {
            return Err(Error::Api(
                ApiError::new(
                    ErrorCode::UserRequired,
                    "only a person of the space can give a former app address to a new app",
                )
                .with_hint("reuse_retired_address"),
            ));
        }
        let role = self.tenant_role(ctx).await?;
        if !matches!(
            role,
            Some(MemberRole::Member | MemberRole::Admin | MemberRole::Owner)
        ) {
            return Err(Error::Api(
                ApiError::new(
                    ErrorCode::PermissionDenied,
                    "only a member of the space can give a former app address to a new app",
                )
                .with_hint("reuse_retired_address"),
            ));
        }
        Ok(())
    }

    /// `createApp`.
    pub async fn create(&self, ctx: &Context, req: CreateApp) -> Result<Written<App>> {
        Ok(self.create_reporting(ctx, req, None).await?.0)
    }

    /// `createApp`, and whether the app got a former address of the tenant (card ADDR-1). A
    /// reuse records `audit.1` (the action and the client; the target and `data.slug` are
    /// added here) in `audit.0`, in one unit with the change; without `audit` a reuse is an
    /// internal error, never an unaudited change.
    pub async fn create_reporting(
        &self,
        ctx: &Context,
        req: CreateApp,
        audit: Option<(Arc<dyn crate::audit::AuditLog>, crate::audit::NewAuditEntry)>,
    ) -> Result<(Written<App>, bool)> {
        refuse_share_link(ctx)?;
        let d = &self.deps;
        authz::require(&*d.authz, &*d.nodes, ctx, req.parent_id, Role::Edit)
            .await
            .map_err(scope_as_permission)?;
        if req.reuse_retired_address {
            self.check_reuse(ctx).await?;
            // The address is a setting of the whole space's links: the person needs `manage`
            // where the app goes (the right to configure apps), which the new node inherits,
            // so a failed reuse can always remove its own node (Kimi re-check 7 of ADDR-1).
            authz::require(&*d.authz, &*d.nodes, ctx, req.parent_id, Role::Manage)
                .await
                .map_err(|_| {
                    Error::Api(
                        ApiError::new(
                            ErrorCode::PermissionDenied,
                            "giving a former address to a new app needs the right to manage \
                             the folder of the app",
                        )
                        .with_hint("reuse_retired_address"),
                    )
                })?;
        }
        let role = self.tenant_role(ctx).await?;
        self.check_guest_policy(ctx, role).await?;
        let input = req.settings.clone().unwrap_or_default();
        let tenant_row = d.store.tenant_settings(ctx.tenant).await?;
        let settings = settings::apply(
            &AppSettings::default(),
            &input,
            Changer {
                is_agent: ctx.actor.is_agent(),
                tenant_role: role,
                public_apps_approved: tenant_row.as_ref().is_some_and(|t| t.public_apps_approved),
            },
        )?;
        // A new app has no live release yet, so no declared role can be chosen as `public_role`.
        if let Some(ref role) = settings.public_role {
            return Err(Error::Api(
                ApiError::new(
                    ErrorCode::ValidationFailed,
                    format!("{role} is not a role of the live release of this app"),
                )
                .with_hint("/settings/public_role"),
            ));
        }
        let name = crate::nodes::validate_name(&req.name)?;
        let limits_hold = self.check_plan(ctx.tenant).await?;
        // The slug is chosen before the node exists, so a refusal leaves nothing behind. The
        // node ID is not known yet: no node had a slug before, so any node stands in.
        let placeholder = NodeId::new();
        let picked = self
            .pick_slug(ctx, &name, placeholder, req.reuse_retired_address)
            .await?;
        if matches!(picked, Picked::Reuse(_)) && audit.is_none() {
            return Err(Error::Internal(
                "a reuse of an app address needs the audit log".into(),
            ));
        }
        self.ensure_tenant(ctx.tenant).await?;
        let new_typed = NewTyped {
            parent_id: req.parent_id,
            name: name.clone(),
            node_type: NODE_TYPE.into(),
            provider: PROVIDER_ID.into(),
            manifest: serde_json::json!({}),
            on_conflict: req.on_conflict,
        };
        let mut reused = false;
        let (written, row) = match picked {
            Picked::Reuse(slug) => {
                // One try: the slug is the name's own, and a race or a deleted app whose purge
                // has not finished holds it (card ADDR-1). The node, the reuse and, on its
                // failure, the removal of the node run in a task of their own: a request dropped
                // meanwhile (a timeout, a closed connection) never stops between them (Kimi
                // re-checks 6 and 8 of ADDR-1).
                let (log, entry) = audit.ok_or_else(|| {
                    Error::Internal("a reuse of an app address needs the audit log".into())
                })?;
                let (store, nodes, c) = (d.store.clone(), d.nodes.clone(), ctx.clone());
                // The task holds the limit lock until the app row is written (or the node is
                // gone again), also when the request is dropped (card PLAN-2).
                let task = tokio::spawn(async move {
                    let _limits = limits_hold;
                    // The node ID is chosen here, so a creation that fails after its commit
                    // (the row read, the response) leaves no node that this task cannot name
                    // and remove (Kimi finding 13 of ADDR-1). Never look a node up by its name:
                    // another request may have made it.
                    let node = NodeId::new();
                    let written = match nodes.create_typed_as(&c, node, new_typed).await {
                        Ok(w) => w,
                        Err(e) => {
                            if may_have_made_the_node(&e) {
                                discard_new_node(&*nodes, &c, node).await;
                            }
                            return Err(e);
                        }
                    };
                    let entry = entry
                        .target("node", node)
                        .data(serde_json::json!({ "slug": slug }));
                    let new_app = store::NewApp {
                        node_id: node,
                        slug,
                        settings,
                    };
                    let done = store
                        .insert_app_reusing(&c, new_app, &*log, entry)
                        .await
                        .and_then(|r| r.ok_or_else(slugs::still_held));
                    match done {
                        Ok(row) => Ok((written, row)),
                        Err(e) => {
                            // Nothing of the app may stay behind, so the same request can be
                            // sent again.
                            discard_new_node(&*nodes, &c, node).await;
                            Err(e)
                        }
                    }
                });
                let out = task
                    .await
                    .map_err(|e| Error::Internal(format!("the address reuse stopped: {e}")))??;
                reused = true;
                out
            }
            Picked::Free(mut free) => {
                let written = d.nodes.create_typed(ctx, new_typed).await?;
                let node = written.value.id;
                // A race may take a free slug between the check and the insert: take the next
                // one.
                let mut row = None;
                let mut tries = 0;
                while row.is_none() {
                    let Some(slug) = free.first().cloned() else {
                        if tries > 3 {
                            return Err(store::no_free_slug());
                        }
                        tries += 1;
                        free = match self.pick_slug(ctx, &name, node, false).await? {
                            Picked::Free(s) => s,
                            Picked::Reuse(_) => Vec::new(),
                        };
                        continue;
                    };
                    free.remove(0);
                    row = d
                        .store
                        .insert_app(
                            ctx,
                            store::NewApp {
                                node_id: node,
                                slug,
                                settings: settings.clone(),
                            },
                        )
                        .await?;
                }
                // The app row counts now: another new app or a plan change may go on.
                drop(limits_hold);
                (written, row.expect("the loop ends with a row"))
            }
        };
        let node = written.value.id;
        // The name for a later refusal of this address ("used by <app>"); best effort.
        if let Err(e) = d
            .store
            .note_app_name(ctx.tenant, &row.slug, node, &name)
            .await
        {
            tracing::warn!(tenant = %ctx.tenant, node = %node, error = %e,
                "could not record the app name of its address");
        }
        if let Some(version) = written.value.head_version {
            let req = CreateTypedNodeRequest {
                tenant_id: ctx.tenant,
                node_id: node,
                parent_id: written.value.parent_id,
                type_name: NODE_TYPE.into(),
                version_id: version,
                manifest: serde_json::json!({}),
                source: Source::Empty,
                by: ctx.actor.into(),
            };
            let delivery =
                crate::providers::reconciler::create_delivery_id(ctx.tenant, node, version);
            use crate::providers::Provider;
            match d.provider.create_typed_node(delivery, req).await {
                Ok(reply) => self.store_status(ctx.tenant, reply.into_inner()).await,
                Err(e) => tracing::warn!(
                    tenant = %ctx.tenant,
                    node = %node,
                    error = %crate::providers::store::error_text(&e),
                    "createTypedNode of a web app failed; the reconciler tries again"
                ),
            }
        }
        let app = self.view(ctx, written.value).await?;
        Ok((
            Written {
                value: app,
                change: written.change,
            },
            reused,
        ))
    }

    async fn store_status(&self, tenant: TenantId, status: crate::providers::ProviderStatus) {
        if let Err(e) = self.deps.provider.report_created(tenant, &status).await {
            tracing::warn!(
                %tenant,
                node = %status.node_id,
                error = %crate::providers::store::error_text(&e),
                "could not store a status of the web app provider"
            );
        }
    }

    /// The web app node with this ID, as the caller sees it (`view`); `404` for another type.
    async fn app_node(&self, ctx: &Context, id: NodeId) -> Result<Node> {
        let node = self.deps.nodes.get(ctx, id).await?;
        if node.kind != NodeKind::Typed || node.node_type.as_deref() != Some(NODE_TYPE) {
            return Err(not_an_app());
        }
        Ok(node)
    }

    /// `getApp`.
    pub async fn get(&self, ctx: &Context, id: NodeId) -> Result<App> {
        refuse_share_link(ctx)?;
        let node = self.app_node(ctx, id).await?;
        self.view(ctx, node).await
    }

    /// `updateAppSettings`.
    pub async fn update_settings(
        &self,
        ctx: &Context,
        id: NodeId,
        input: SettingsInput,
        if_revision: Option<i64>,
    ) -> Result<Written<App>> {
        refuse_share_link(ctx)?;
        let d = &self.deps;
        let node = self.app_node(ctx, id).await?;
        authz::require(&*d.authz, &*d.nodes, ctx, id, Role::Manage).await?;
        if input.is_empty() {
            return Err(Error::Api(
                ApiError::new(ErrorCode::ValidationFailed, "name at least one setting")
                    .with_hint("/"),
            ));
        }
        if if_revision.is_some_and(|r| r != node.revision) {
            return Err(crate::nodes::rules::precondition_failed());
        }
        let role = self.tenant_role(ctx).await?;
        let who = Changer {
            is_agent: ctx.actor.is_agent(),
            tenant_role: role,
            public_apps_approved: false,
        };
        // A change of the automatic rollback waits for a release of the app that runs (card
        // W-3c, Kimi round 7, finding 2): an automatic release checks the setting under the
        // live switch before it changes anything, and the setting must not change after that
        // check, or the release would stop half way. `409` with `retry_after` when the switch
        // stays busy.
        let _switch = match input.auto_rollback {
            Some(_) => Some(self.lock_live_switch(ctx.tenant, id).await?),
            None => None,
        };
        // Read, check and write with a compare-and-swap: when another change lands between the
        // read and the write, read again and run the rules again on the newer row, so a write
        // based on an old copy never puts back a value the rules refuse (review W-1, 1).
        let mut change = None;
        for _ in 0..UPDATE_TRIES {
            let row = d.store.get_app(ctx.tenant, id).await?.ok_or_else(|| {
                Error::Api(
                    ApiError::new(ErrorCode::Conflict, "the app is still being set up")
                        .with_hint("try again in a few seconds"),
                )
            })?;
            let approved = d
                .store
                .tenant_settings(ctx.tenant)
                .await?
                .is_some_and(|t| t.public_apps_approved);
            let next = settings::apply(
                &row.settings,
                &input,
                Changer {
                    public_apps_approved: approved,
                    ..who
                },
            )?;
            // `public_role`, when set to a role name, must name a role declared in the live
            // manifest (decision 0010); setting it to `null` clears it even without a live
            // release. Checked inside the CAS loop so a concurrent release is respected.
            if let Some(Some(ref role)) = input.public_role {
                let live = self.live_roles(ctx.tenant, id).await?;
                if !live.iter().any(|r| r.name == *role) {
                    return Err(Error::Api(
                        ApiError::new(
                            ErrorCode::ValidationFailed,
                            format!("{role} is not a role of the live release of this app"),
                        )
                        .with_hint("/public_role"),
                    ));
                }
            }
            let data = store::settings_changed_data(&input.names(), &next);
            if let Some((_, c)) = d
                .store
                .update_settings(ctx, id, &row.settings, &next, data)
                .await?
            {
                change = Some(c);
                break;
            }
        }
        let change = change.ok_or_else(|| {
            Error::Api(
                ApiError::new(
                    ErrorCode::PreconditionFailed,
                    "the settings were changed by someone else at the same time",
                )
                .with_hint("read the app again and repeat the change"),
            )
        })?;
        let node = d.nodes.get(ctx, id).await?;
        let app = self.view(ctx, node).await?;
        Ok(Written { value: app, change })
    }

    /// The `access` and `public_role` of app.yaml at the first publish of an app (cards APP-1
    /// and PUBROLE-1; `contracts/manifests/app.schema.json`: only the first deployment's values
    /// are used as initial `AppSettings`). Called after the release of the app's first live
    /// deployment, under its live switch. True when the settings changed.
    ///
    /// The manifest never opens an app or widens its public role by itself:
    /// - The publisher must be a person acting for themselves (`ctx.actor.is_user()`), never an
    ///   agent (also not an approved agent publish).
    /// - A person acting for themselves must have made the deployment (`dep.created_by.is_user()`)
    ///   and written its `app.yaml` ([`Self::manifest_by_person`]).
    /// - The publisher must hold `manage` (`configure`) on the app.
    /// - When `app.yaml` asks for `access: public`, [`settings::apply`] must allow it (platform
    ///   admin approval and owner/admin of the tenant); if refused, neither `access` nor
    ///   `public_role` is applied.
    /// - Otherwise (`access` not `public` in `app.yaml`, or app already `public`), a declared
    ///   `public_role` is applied only when the person-authorship and `manage` checks above pass.
    ///
    /// The change is an ordinary settings change of the publisher (`app.settings_changed`, with
    /// the report widget off when the app becomes public, decision 0006-19).
    pub(crate) async fn apply_manifest_access(
        &self,
        ctx: &Context,
        app: NodeId,
        manifest: &Value,
        dep: &store::DeploymentRow,
    ) -> Result<bool> {
        let asks_public = manifest.get("access").and_then(Value::as_str)
            == Some(settings::Access::Public.as_str());
        let manifest_public_role = manifest
            .get("public_role")
            .and_then(Value::as_str)
            .filter(|r| {
                roles::valid_role_name(r)
                    && roles::manifest_roles(manifest).iter().any(|m| m.name == *r)
            })
            .map(str::to_string);
        if (!asks_public && manifest_public_role.is_none())
            || !ctx.actor.is_user()
            || !dep.created_by.is_user()
            || !self.manifest_by_person(ctx, &dep.source).await
        {
            return Ok(false);
        }
        let d = &self.deps;
        if authz::require(&*d.authz, &*d.nodes, ctx, app, Role::Manage)
            .await
            .is_err()
        {
            return Ok(false);
        }
        let role = self.tenant_role(ctx).await?;
        for _ in 0..UPDATE_TRIES {
            let Some(row) = d.store.get_app(ctx.tenant, app).await? else {
                return Ok(false);
            };
            let want_access = asks_public && row.settings.access != settings::Access::Public;
            let want_role = if row.settings.public_role.is_none() {
                manifest_public_role.clone()
            } else {
                None
            };
            if !want_access && want_role.is_none() {
                return Ok(false);
            }
            let input = SettingsInput {
                access: want_access.then_some(settings::Access::Public),
                public_role: want_role.map(Some),
                ..SettingsInput::default()
            };
            let approved = d
                .store
                .tenant_settings(ctx.tenant)
                .await?
                .is_some_and(|t| t.public_apps_approved);
            let Ok(next) = settings::apply(
                &row.settings,
                &input,
                Changer {
                    is_agent: false,
                    tenant_role: role,
                    public_apps_approved: approved,
                },
            ) else {
                // Not approved, or not an owner or admin: neither access nor public_role applies.
                return Ok(false);
            };
            let data = store::settings_changed_data(&input.names(), &next);
            if d.store
                .update_settings(ctx, app, &row.settings, &next, data)
                .await?
                .is_some()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// True when a person acting for themselves wrote the app.yaml of a deployment source, as
    /// the publisher can see it (card APP-1): the root `app.yaml` entry of a folder source, or
    /// the archive of a file source. Each version of the chain counts: a restore by a person of
    /// a version an agent wrote is still the agent's text. A version that cannot be read (no
    /// `view`, gone, trashed) or a chain longer than [`MAX_RESTORE_CHAIN`] gives false (fail
    /// closed). A person who copies or uploads the bytes again writes a new version of their
    /// own: that person wrote the file.
    pub(crate) async fn manifest_by_person(
        &self,
        ctx: &Context,
        source: &store::DeploymentSource,
    ) -> bool {
        self.manifest_by_person_checked(ctx, source)
            .await
            .unwrap_or(false)
    }

    /// [`Self::manifest_by_person`], but a read that failed (not "no `view`" or "gone") is an error:
    /// for the publish summary, which must not promise an outcome that the publish does not have.
    pub(crate) async fn manifest_by_person_checked(
        &self,
        ctx: &Context,
        source: &store::DeploymentSource,
    ) -> Result<bool> {
        let start = match source.kind.as_str() {
            "file" => source.node_id.zip(source.version_id),
            "folder" => source
                .files
                .as_ref()
                .and_then(|f| f.iter().find(|f| f.path == "app.yaml"))
                .map(|f| (f.node_id, f.version_id)),
            _ => None,
        };
        let Some((node, mut version)) = start else {
            return Ok(false);
        };
        for _ in 0..MAX_RESTORE_CHAIN {
            let v = match self.deps.versions.get(ctx, node, version).await {
                Ok(v) => v,
                Err(Error::Api(e))
                    if !matches!(e.code, ErrorCode::Internal | ErrorCode::Unavailable) =>
                {
                    return Ok(false);
                }
                Err(e) => return Err(e),
            };
            if !v.actor.is_user() {
                return Ok(false);
            }
            match v.restored_from {
                Some(from) => version = from,
                None => return Ok(true),
            }
        }
        Ok(false)
    }

    /// `listAppDeployments`, newest first.
    pub async fn list_deployments(
        &self,
        ctx: &Context,
        id: NodeId,
        environment: Option<Environment>,
        page: PageRequest,
    ) -> Result<Page<AppDeployment>> {
        refuse_share_link(ctx)?;
        let node = self.app_node(ctx, id).await?;
        let urls = self.urls(ctx.tenant, &node).await?;
        let edit = node.my_role.is_some_and(|r| r >= Role::Edit);
        let p = self
            .deps
            .store
            .list_deployments(ctx.tenant, id, environment, page)
            .await?;
        Ok(Page {
            items: p
                .items
                .iter()
                .map(|r| deployment_view(r, &urls, edit))
                .collect(),
            next_cursor: p.next_cursor,
        })
    }

    /// `getAppDeployment`. With `wait` (seconds, capped at [`MAX_WAIT`]), the call holds while
    /// the deployment's stages run (`pending`, `running`) until its state changes; a
    /// deployment that is not moving is answered at once. No busy loop: the wait sleeps on the
    /// changes of this process and looks at the store again every `poll_every` for changes of
    /// other servers.
    pub async fn get_deployment(
        &self,
        ctx: &Context,
        id: NodeId,
        deployment: Uuid,
        wait: Duration,
    ) -> Result<AppDeployment> {
        refuse_share_link(ctx)?;
        let node = self.app_node(ctx, id).await?;
        let urls = self.urls(ctx.tenant, &node).await?;
        let edit = node.my_role.is_some_and(|r| r >= Role::Edit);
        let store = &self.deps.store;
        let first = store
            .get_deployment(ctx.tenant, id, deployment)
            .await?
            .ok_or_else(|| Error::not_found("deployment"))?;
        let wait = wait.min(self.deps.config.max_wait).min(MAX_WAIT);
        if wait.is_zero() || !first.state.is_moving() {
            return Ok(deployment_view(&first, &urls, edit));
        }
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let now = store
                .get_deployment(ctx.tenant, id, deployment)
                .await?
                .ok_or_else(|| Error::not_found("deployment"))?;
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if now.state != first.state || left.is_zero() {
                return Ok(deployment_view(&now, &urls, edit));
            }
            let nap = left.min(self.deps.config.poll_every);
            tokio::select! {
                _ = &mut notified => {}
                _ = tokio::time::sleep(nap) => {}
            }
        }
    }

    /// The addresses of an app: its live URL and the base of its preview hosts.
    async fn urls(&self, tenant: TenantId, node: &Node) -> Result<Urls> {
        let t = match self.deps.store.tenant_settings(tenant).await? {
            Some(t) => t,
            None => provisional_tenant(&self.deps.tenants.find(tenant).await?),
        };
        let slug = match self.deps.store.get_app(tenant, node.id).await? {
            Some(r) => r.slug,
            None => provisional_slug(&node.name),
        };
        Ok(Urls {
            domain: self.deps.config.apps_domain.clone(),
            tenant_slug: t.slug,
            app_slug: slug,
        })
    }

    /// The live host of the app `row` under the apps domain (never a custom domain).
    async fn live_host(&self, row: &AppRow) -> Result<String> {
        let t = match self.deps.store.tenant_settings(row.tenant_id).await? {
            Some(t) => t,
            None => provisional_tenant(&self.deps.tenants.find(row.tenant_id).await?),
        };
        Ok(format!(
            "{}.{}.{}",
            row.slug, t.slug, self.deps.config.apps_domain
        ))
    }

    /// The `App` answer of a web app node the caller sees.
    async fn view(&self, ctx: &Context, node: Node) -> Result<App> {
        let d = &self.deps;
        let row = d.store.get_app(ctx.tenant, node.id).await?;
        let urls = self.urls(ctx.tenant, &node).await?;
        let typed = d.typed.get(ctx.tenant, node.id).await?;
        let edit = node.my_role.is_some_and(|r| r >= Role::Edit);
        let live = match row.as_ref().and_then(|r| r.live_deployment_id) {
            Some(live) => d.store.get_deployment(ctx.tenant, node.id, live).await?,
            None => None,
        };
        let always_on = live
            .as_ref()
            .filter(|l| keeper::asks_always_on(l.manifest.as_ref()))
            .map(|l| l.id);
        let live = live.map(|r| deployment_view(&r, &urls, edit));
        let previews = if edit && row.is_some() {
            // The newest 100 ready previews: other states and expired ones are filtered in the
            // query, so they never push a ready preview out of the page (card SEC-2).
            d.store
                .list_open_previews(
                    ctx.tenant,
                    node.id,
                    crate::now(),
                    true,
                    PageRequest {
                        cursor: None,
                        limit: Some(100),
                    },
                )
                .await?
                .items
                .iter()
                .map(|r| deployment_view(r, &urls, edit))
                .collect()
        } else {
            Vec::new()
        };
        let mut status = app_status(&node, row.as_ref(), typed.as_ref(), live.is_some());
        if let Some(deployment) = always_on.filter(|_| status.state == ProviderState::Ready) {
            let standing = d
                .store
                .always_on_standing(ctx.tenant, node.id, deployment, d.config.limits.sandboxes)
                .await?;
            if let Some((state, reason, message)) = always_on_status(standing, edit) {
                status.state = state;
                status.reason = Some(reason.into());
                status.message = Some(message.into());
            }
        }
        let release_watch = match row.as_ref().and_then(|r| r.live_deployment_id) {
            Some(live) if edit => d
                .store
                .latest_rollback_watch(ctx.tenant, node.id)
                .await?
                .and_then(|w| rollback::ReleaseWatch::of(&w, live)),
            _ => None,
        };
        let my_permissions = match node.my_role {
            Some(r) => {
                let can_share = node.my_can_share.unwrap_or(false);
                let can_manage_roles = can_share
                    || self
                        .holds_grants_roles_in(
                            ctx,
                            node.id,
                            live.as_ref().and_then(|d| d.manifest.as_ref()),
                        )
                        .await?;
                Some(AppPermissions::of(
                    Some(r),
                    can_share,
                    can_manage_roles,
                    ctx.actor.is_agent(),
                ))
            }
            None => None,
        };
        Ok(App {
            settings: row.as_ref().map(|r| r.settings.clone()).unwrap_or_default(),
            slug: urls.app_slug.clone(),
            url: urls.live(),
            status,
            live_deployment: live,
            previews,
            release_watch,
            my_permissions,
            node,
        })
    }
}

/// Whether a failed node creation may have made its node: a refusal shown to the client (a
/// name taken, no right, an invalid parent; status below 500) comes before the commit and
/// makes nothing. Any other error (the database, the commit, the read after it) may come after
/// the commit.
fn may_have_made_the_node(e: &Error) -> bool {
    match e {
        Error::Api(_) => e.http_status() >= 500,
        _ => true,
    }
}

/// Trashes and purges a web app node that a request made but could not give an app row (a failed
/// reuse of a former address), as the caller. Best effort: a failure is logged. The purge needs
/// the right to delete for good; without it (a member on a team plan) the node waits in the
/// trash, which empties itself, and a restore of it fails (no app row).
async fn discard_new_node(nodes: &dyn NodeStore, ctx: &Context, node: NodeId) {
    // The caller has `manage` on the node (checked before the reuse); a passing failure gets
    // five more tries over about three seconds.
    let mut tries = 0;
    while let Err(e) = nodes.trash(ctx, node, None).await {
        tries += 1;
        if tries >= 6 {
            tracing::warn!(tenant = %ctx.tenant, node = %node, error = %e,
                "could not trash the node of a failed app address reuse");
            return;
        }
        tokio::time::sleep(Duration::from_millis(200 * tries)).await;
    }
    if let Err(e) = nodes.purge(ctx, node).await {
        tracing::info!(tenant = %ctx.tenant, node = %node, error = %e,
            "the node of a failed app address reuse stays in the trash");
    }
}

/// The slug that [`AppService::pick_slug`] chose.
enum Picked {
    /// Free slugs, the best first.
    Free(Vec<String>),
    /// The name's own slug, a former address of the tenant (card ADDR-1).
    Reuse(String),
}

/// The slug a copy or a racing read shows before its row exists.
fn provisional_slug(name: &str) -> String {
    slugs::candidates(name, SlugKind::App, 1)
        .pop()
        .unwrap_or_else(|| "app-2".into())
}

/// The addresses of one app.
struct Urls {
    domain: String,
    tenant_slug: String,
    app_slug: String,
}

impl Urls {
    fn live(&self) -> String {
        format!(
            "https://{}.{}.{}",
            self.app_slug, self.tenant_slug, self.domain
        )
    }

    fn preview(&self, short_id: &str) -> String {
        format!(
            "https://{short_id}--{}.{}.{}",
            self.app_slug, self.tenant_slug, self.domain
        )
    }
}

/// `App.status`: the trash and the provider's state first, then `provisioning` until the first
/// live deployment.
fn app_status(
    node: &Node,
    row: Option<&AppRow>,
    typed: Option<&crate::providers::store::TypedNodeRow>,
    has_live: bool,
) -> AppStatus {
    let at = typed.map(|t| t.state_at).unwrap_or(node.updated_at);
    let status = |state, reason: &str| AppStatus {
        state,
        reason: Some(reason.to_string()),
        message: None,
        at,
    };
    if node.trashed_at.is_some() {
        return status(ProviderState::Suspended, "trashed");
    }
    if let Some(t) = typed
        && matches!(
            t.state,
            ProviderState::Suspended
                | ProviderState::Failed
                | ProviderState::Degraded
                | ProviderState::Deleted
                | ProviderState::Updating
        )
    {
        return AppStatus {
            state: t.state,
            reason: t.reason.clone(),
            message: t.message.clone(),
            at,
        };
    }
    if row.is_none() || !has_live {
        return status(ProviderState::Provisioning, "no_deployment");
    }
    AppStatus {
        state: ProviderState::Ready,
        reason: None,
        message: None,
        at,
    }
}

/// Why the live version of an always-on app does not run now (card LR-5b): the state, the reason and
/// the text of its status. `None`: it runs. It never names another app, because the reader may not see
/// that one. The waits that only one server process knows (a start that failed, an instance that stays
/// unhealthy) read as "starts soon".
///
/// Without `edit` the reader gets the reason and one text for it. The state follows from the reason too:
/// nothing says what other apps do, what the plan is, or whether the space is full.
fn always_on_status(
    standing: Option<limits::AlwaysOnStanding>,
    edit: bool,
) -> Option<(ProviderState, &'static str, &'static str)> {
    use ProviderState::{Degraded, Ready};
    if !edit {
        return always_on_status(standing, true).map(|(_, reason, _)| match reason {
            "always_on_backoff" => (
                Degraded,
                reason,
                "The app does not run now. It starts again after a wait.",
            ),
            _ => (
                Ready,
                reason,
                "The app may sleep now. It starts when somebody opens it.",
            ),
        });
    }
    const WAITING: &str = "always_on_waiting";
    let Some(s) = standing else {
        return Some((
            Ready,
            WAITING,
            "This server keeps no app always on now. The app sleeps when nobody uses it.",
        ));
    };
    if !s.allowed {
        return Some((
            Ready,
            WAITING,
            "The plan of this space has no always-on apps. The app sleeps when nobody uses it.",
        ));
    }
    if !s.kept {
        return Some((
            Ready,
            WAITING,
            "Another app of this space is always on, and the space has no more places for that. This app sleeps when nobody uses it.",
        ));
    }
    if s.up {
        return None;
    }
    let crashes = s.last_restart.filter(|(crashes, _)| *crashes > 0);
    if crashes.is_some()
        && store::RestartPolicy::default()
            .step(crashes, true)
            .is_none()
    {
        return Some((
            Degraded,
            "always_on_backoff",
            "The app crashed again and again. It starts again after a wait of up to 5 minutes.",
        ));
    }
    if s.full {
        return Some((
            Degraded,
            WAITING,
            "Other apps and previews of this space run in every place. The app starts when one of them sleeps.",
        ));
    }
    Some((Ready, WAITING, "The app is not running. It starts soon."))
}

/// The `AppDeployment` answer. Without `edit`, stage messages, stage error details and the
/// check result are left out (they can quote log lines), and so are the names of tables and routines
/// that a migration closed to `PUBLIC` and the source but its kind: who may open an app may have
/// no role on its database or on the folder of its code.
fn deployment_view(r: &DeploymentRow, urls: &Urls, edit: bool) -> AppDeployment {
    let stages = r
        .stages
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|mut s| {
            if !edit && let Some(o) = s.as_object_mut() {
                o.insert("message".into(), Value::Null);
                if let Some(e) = o.get_mut("error").and_then(Value::as_object_mut) {
                    e.remove("details");
                }
            }
            s
        })
        .collect();
    let mut migrations = r.migrations.as_array().cloned().unwrap_or_default();
    if !edit {
        for run in migrations.iter_mut().filter_map(Value::as_object_mut) {
            run.remove("closed_to_public");
        }
    }
    let url = match r.environment {
        Environment::Live => Some(urls.live()),
        Environment::Preview => match r.state {
            DeploymentState::Ready | DeploymentState::Running | DeploymentState::Pending => {
                Some(urls.preview(&r.short_id))
            }
            _ => None,
        },
    };
    AppDeployment {
        id: r.id,
        app_id: r.app_node_id,
        environment: r.environment,
        state: r.state,
        version_id: r.version_id,
        label: r.label.clone(),
        draft: r.draft.clone(),
        source: SourceView {
            kind: r.source.kind.clone(),
            node_id: if edit { r.source.node_id } else { None },
            version_id: if edit { r.source.version_id } else { None },
            files: if edit { r.source.files.clone() } else { None },
        },
        url,
        manifest: r.manifest.clone(),
        bindings: Vec::new(),
        migrations,
        stages,
        check: if edit { r.check_result.clone() } else { None },
        created_by: r.created_by,
        created_at: r.created_at,
        published_at: r.published_at,
        reclaimed_at: r.artifacts_reclaimed_at,
    }
}

#[cfg(test)]
mod always_on_tests {
    use super::*;

    /// The status of an always-on app that does not run says why (card LR-5b).
    #[test]
    fn the_status_gives_the_reason() {
        use ProviderState::{Degraded, Ready};
        let s = |secs| std::time::Duration::from_secs(secs);
        let up = limits::AlwaysOnStanding {
            allowed: true,
            kept: true,
            up: true,
            full: false,
            last_restart: Some((3, s(1))),
        };
        let down = limits::AlwaysOnStanding { up: false, ..up };
        let quiet = limits::AlwaysOnStanding {
            last_restart: None,
            ..down
        };
        let mut texts = std::collections::HashMap::new();
        for (standing, want) in [
            (None, Some((Ready, "always_on_waiting", "server"))),
            (Some(up), None),
            (Some(down), Some((Degraded, "always_on_backoff", "crashed"))),
            // Its wait is over, or the platform ended it: that is no crash.
            (
                Some(limits::AlwaysOnStanding {
                    last_restart: Some((3, s(200))),
                    ..down
                }),
                Some((Ready, "always_on_waiting", "soon")),
            ),
            (
                Some(limits::AlwaysOnStanding {
                    last_restart: Some((0, s(1))),
                    ..down
                }),
                Some((Ready, "always_on_waiting", "soon")),
            ),
            (
                Some(limits::AlwaysOnStanding {
                    full: true,
                    ..quiet
                }),
                Some((Degraded, "always_on_waiting", "every place")),
            ),
            (Some(quiet), Some((Ready, "always_on_waiting", "soon"))),
            (
                Some(limits::AlwaysOnStanding { kept: false, ..up }),
                Some((Ready, "always_on_waiting", "Another app")),
            ),
            (
                Some(limits::AlwaysOnStanding {
                    kept: false,
                    allowed: false,
                    ..up
                }),
                Some((Ready, "always_on_waiting", "plan")),
            ),
        ] {
            let got = always_on_status(standing, true);
            let same = match (got, want) {
                (None, None) => true,
                (Some(g), Some(w)) => (g.0, g.1) == (w.0, w.1) && g.2.contains(w.2),
                _ => false,
            };
            assert!(same, "{standing:?}: {got:?}, not {want:?}");
            // Without `edit`: one answer for each reason, whatever the others do.
            let read = always_on_status(standing, false);
            assert_eq!(read.map(|r| r.1), want.map(|w| w.1), "{standing:?}");
            if let Some((state, reason, text)) = read {
                let crashed = reason == "always_on_backoff";
                assert_eq!(state, if crashed { Degraded } else { Ready });
                assert!(
                    !["plan", "space", "place", "other", "server"]
                        .iter()
                        .any(|w| text.to_lowercase().contains(w))
                );
                assert_eq!(*texts.entry(reason).or_insert(text), text);
            }
        }
    }
}
