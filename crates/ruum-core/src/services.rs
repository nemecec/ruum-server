//! The set of module implementations that the API, MCP and WebDAV faces use.
//!
//! `ruum-server` builds one `Services` at start (Postgres, object storage and SpiceDB backed).
//! Tests use [`Services::in_memory`].

use crate::agents::{
    AgentStore,
    memory::MemoryAgentStore,
    oauth::{MemoryOAuthServer, OAuthServer},
};
use crate::audit::{AuditLog, memory::MemoryAuditLog};
use crate::authz::{Authz, Freshness, NoFreshness, memory::MemoryAuthz};
use crate::blobs::{
    BlobStore, ContentSigner, Transfers,
    memory::{ContentDeps, MemoryBlobStore, MemoryContentStore},
};
use crate::databases::{
    DatabaseParts, DatabaseService, Engines, MemoryDatabaseStore, build as build_databases,
};
use crate::gateway_invalidations::{GatewayFeed, memory::MemoryGatewayInvalidations};
use crate::identity::{
    IdentityStore, OidcClient, TokenIssuer,
    idempotency::{IdempotencyStore, MemoryIdempotencyStore},
    memory::{MemoryArea, MemoryDeps, MemoryIdentityStore, MemoryOidcClient, MemoryTokenIssuer},
};
use crate::journal::{Journal, memory::MemoryJournal};
use crate::nodes::{NodeStore, memory::MemoryNodeStore};
use crate::privacy::keys::{LocalKekWrapper, MemoryTenantKeyStore, TenantKeys};
use crate::providers::ProviderRegistry;
use crate::providers::store::{MemoryTypedNodeStore, TypedNodeStore};
use crate::search::{Search, memory::MemorySearch};
use crate::sharing::{SharingStore, memory::MemorySharingStore};
use crate::tags::{TagStore, memory::MemoryTagStore};
use crate::tenants::{TenantStore, memory::MemoryTenantStore};
use crate::versions::{DiffService, PluginDiffService, VersionStore};
use std::sync::Arc;

/// All module implementations, behind their traits.
#[derive(Clone)]
pub struct Services {
    pub tenants: Arc<dyn TenantStore>,
    pub identity: Arc<dyn IdentityStore>,
    pub oidc: Arc<dyn OidcClient>,
    pub tokens: Arc<dyn TokenIssuer>,
    pub agents: Arc<dyn AgentStore>,
    pub oauth: Arc<dyn OAuthServer>,
    pub nodes: Arc<dyn NodeStore>,
    pub blobs: Arc<dyn BlobStore>,
    pub transfers: Arc<dyn Transfers>,
    pub versions: Arc<dyn VersionStore>,
    pub diffs: Arc<dyn DiffService>,
    pub tags: Arc<dyn TagStore>,
    pub authz: Arc<dyn Authz>,
    /// The tenant's newest relationship token for each request (decision 0002-4): the outbox
    /// with Postgres (`authz::outbox::PgFreshness`), nothing in memory.
    pub freshness: Arc<dyn Freshness>,
    pub sharing: Arc<dyn SharingStore>,
    pub journal: Arc<dyn Journal>,
    pub search: Arc<dyn Search>,
    pub audit: Arc<dyn AuditLog>,
    /// The `Idempotency-Key` store of writes.
    pub idempotency: Arc<dyn IdempotencyStore>,
    /// The database engines (card D-1): Postgres on the data cluster (E-2) on a server, the
    /// memory engine in [`Services::in_memory`] only. A missing engine refuses
    /// `createDatabase` (`422`, no node).
    pub database_engines: Engines,
    /// The tenant pseudonym keys (card Q-4), wrapped by the KEK of `wrapper_from_env` on a
    /// server, by a random in-memory KEK in [`Services::in_memory`].
    pub tenant_keys: Arc<TenantKeys>,
    /// The `typed_nodes` rows and the hook deliveries (card P-2).
    pub typed_nodes: Arc<dyn TypedNodeStore>,
    /// The providers of typed nodes: `ruum.database`.
    pub providers: Arc<ProviderRegistry>,
    /// `createDatabase`, `getDatabase`, `updateDatabaseManifest`.
    pub databases: Arc<DatabaseService>,
    /// The provider `ruum.webapp` and the app operations of card W-1 (`crate::apps::install`).
    pub apps: Arc<crate::apps::AppService>,
    /// The stored usage of the apps and the hard caps (card I-8), over the store that
    /// `crate::apps::install` got.
    pub usage: Arc<crate::usage::UsageService>,
    /// Where the instances of sandbox deployments run, for the gateway's `upstream` route (card
    /// G-1b). `None` until the Docker wiring (I-4) gives one: the route then answers
    /// `not_running` and the gateway shows its status page (fail closed).
    pub sandboxes: Option<Arc<crate::apps::sandboxes::SandboxDirectory>>,
    /// The issuer of workload tokens (card R-3, `RUUM_WORKLOAD_TOKEN_KEY_FILE`): what the node
    /// `SpecMaker` of card I-4 calls to fill `WorkloadSpec::workload_token`. `None` without a key.
    pub workload_tokens: Option<Arc<crate::apps::workload_tokens::WorkloadTokenIssuer>>,
    /// The private key of the platform user tokens (the app gateway's key, decision 0006-1):
    /// the core signs the `Ruum-User` of an internal gateway call with it (cards B-3b and G-3;
    /// `RUUM_APP_USER_TOKEN_KEY_FILE`). The runtime API holds no private key. `None`: the core
    /// refuses every internal gateway call with an internal error (`500`; the runtime API maps it
    /// to `503 core_failed`), so no call passes (fail closed).
    pub app_user_tokens: Option<Arc<crate::apps::workload_tokens::Ed25519Key>>,
    /// The public keys that check a `Ruum-User`, which the runtime driver puts into each sandbox
    /// (card APP-KEYS, `crate::runtime::app_keys`). `None`: the sandboxes get no key file.
    pub app_keys: Option<Arc<crate::runtime::AppKeys>>,
    /// The runtime driver's record of which sandbox has which address (card RT-GATE,
    /// `crate::runtime::peers`): the runtime API's caller network check asks it through the
    /// internal route `peer`. `None` (the memory driver, a server without sandboxes): that
    /// route refuses every peer, so the runtime API refuses every request (fail closed).
    pub runtime_peers: Option<Arc<dyn crate::runtime::PeerBook>>,
    /// The rate limit of app-to-app API checks per calling principal (card B-3b,
    /// `apps::call_rates`).
    pub app_calls: Arc<crate::apps::call_rates::AppCallLimiter>,
    /// The scheduled jobs of apps (card R-5, `apps::jobs`): their shared rows and the
    /// scheduler's credential. `None`: no jobs (the routes refuse, and so does a deployment
    /// with `jobs`). Set by [`Services::set_app_jobs`].
    pub app_jobs: Option<Arc<crate::apps::jobs::AppJobs>>,
    /// The telemetry store, its class source and the read operations (card O-2): in memory
    /// here; the server and the Postgres suites install the Postgres class source.
    pub telemetry: Arc<crate::telemetry::query::TelemetryService>,
    /// The templates (card L-1): the gallery of a `TemplateSource` and the template
    /// operations. Empty in memory; the server loads `RUUM_GALLERY_DIR`.
    pub templates: Arc<crate::templates::TemplateService>,
    /// The provider `ruum.issue` and the issue operations (card X-1, `crate::issues::install`):
    /// the memory store here; the server and the Postgres suites install the Postgres store.
    pub issues: Arc<crate::issues::IssueService>,
    /// The setups of `instantiateTemplate` (card L-2): `template_setups` on a server, memory
    /// here.
    pub template_setups: Arc<dyn crate::templates::setup::SetupStore>,
    /// Public projects, limited to childless items (card V-1a): `project_publications` on a
    /// server, memory here.
    pub publications: Arc<crate::publication::PublicationService>,
    /// Shared per-visitor and per-database rate limits for `queryPublicDatabase` (card PUBQ-2,
    /// backlog T-250): `public_query_limits` in Postgres on a server, memory here.
    pub public_query_limiter: Arc<dyn crate::databases::query::PublicQueryLimiterStore>,
    /// The changes that the app gateways must hear of (card GW-FEED, backlog T-190): the table
    /// `gateway_invalidations` in Postgres on a server, memory here.
    pub gateway_feed: Arc<GatewayFeed>,
}

/// The concrete in-memory stores behind a [`Services::in_memory_with_handles`] set, for tests
/// that look inside them.
#[derive(Clone)]
pub struct MemoryHandles {
    pub mailer: Arc<crate::tenants::mail::MemoryMailer>,
    pub idempotency: Arc<MemoryIdempotencyStore>,
    pub authz: Arc<MemoryAuthz>,
    pub journal: Arc<MemoryJournal>,
    pub nodes: Arc<MemoryNodeStore>,
    pub content: Arc<MemoryContentStore>,
    pub typed: Arc<MemoryTypedNodeStore>,
    pub databases: Arc<MemoryDatabaseStore>,
    pub gateway_invalidations: Arc<MemoryGatewayInvalidations>,
}

impl Services {
    /// Turns on scheduled jobs (card R-5). Call it after the apps area is installed.
    pub fn set_app_jobs(&mut self, jobs: crate::apps::jobs::AppJobs) {
        self.app_jobs = Some(Arc::new(jobs));
        self.apps.enable_jobs();
    }

    /// The rule whether an app may run now (card TRASHSTOP), with the usage caps of
    /// [`Services::usage`] as it is set now.
    pub fn run_gate(&self) -> crate::apps::run_gate::RunGate {
        let usage = self.usage.clone();
        crate::apps::run_gate::RunGate::new(
            self.apps.store().clone(),
            Arc::new(move |tenant, env| usage.stops(tenant, env)),
        )
    }

    /// All in-memory implementations. For unit tests and for running without Docker.
    pub fn in_memory() -> Self {
        Self::in_memory_with_handles().0
    }

    /// [`Services::in_memory`] and the concrete stores behind it.
    pub fn in_memory_with_handles() -> (Self, MemoryHandles) {
        // The modules that others read and write are built once, as concrete types (other
        // stores take them so), and shared.
        let tokens: Arc<dyn TokenIssuer> = Arc::new(MemoryTokenIssuer::default());
        let authz = Arc::new(MemoryAuthz::default());
        let gateway_invalidations = Arc::new(MemoryGatewayInvalidations::default());
        let journal = Arc::new(MemoryJournal::default());
        journal.set_invalidations(gateway_invalidations.clone());
        let nodes = Arc::new(MemoryNodeStore::new(authz.clone(), journal.clone()));
        let typed = Arc::new(MemoryTypedNodeStore::new());
        nodes.set_typed(typed.clone());
        let audit = Arc::new(MemoryAuditLog::with_journal(journal.clone()));
        // The stores of the identity, tenants and agents area share one state. The sharing
        // store is the member cleanup and the node store holds the root folders (set below).
        let mailer = Arc::new(crate::tenants::mail::MemoryMailer::default());
        let area = Arc::new(MemoryArea::new(MemoryDeps {
            mailer: mailer.clone(),
            tokens: tokens.clone(),
            authz: Some(authz.clone() as Arc<dyn Authz>),
            nodes: Some(nodes.clone() as Arc<dyn NodeStore>),
            journal: Some(journal.clone() as Arc<dyn Journal>),
            audit: Some(audit.clone() as Arc<dyn AuditLog>),
            gateway_invalidations: Some(gateway_invalidations.clone()),
            ..MemoryDeps::default()
        }));
        let tenants = Arc::new(MemoryTenantStore::new(area.clone()));
        let sharing = Arc::new(MemorySharingStore::new(
            authz.clone(),
            nodes.clone(),
            tenants.clone(),
            journal.clone(),
        ));
        area.set_member_cleanup(sharing.clone());
        // Share emails go through the area's mailer (in memory: sent at once).
        sharing.set_mail(area.deps.mailer.clone(), area.deps.public_url.clone());
        area.set_root_created(nodes.clone());
        nodes.set_tenants(tenants.clone());
        let tags = Arc::new(MemoryTagStore::new(
            authz.clone(),
            nodes.clone(),
            journal.clone(),
            tenants.clone(),
        ));
        let search = Arc::new(MemorySearch::new(
            authz.clone(),
            nodes.clone(),
            tags.clone(),
        ));
        let cursor_key = tokens.derive_key(crate::paging::CURSOR_KEY_PURPOSE);
        nodes.set_cursor_key(cursor_key);
        sharing.set_cursor_key(cursor_key);
        tags.set_cursor_key(cursor_key);
        search.set_cursor_key(cursor_key);
        // The content store (uploads, downloads, versions). The node store is `heads`
        // (`versions::HeadUpdate`), so a new version sets the file's `head_version` and
        // `size_bytes`; the content store copies the head of a file for `copyNode`.
        let blobs: Arc<dyn BlobStore> = Arc::new(MemoryBlobStore::default());
        let content = Arc::new(MemoryContentStore::new(
            ContentDeps {
                nodes: nodes.clone(),
                authz: authz.clone(),
                journal: journal.clone(),
                blobs: blobs.clone(),
                tenants: Some(tenants.clone()),
                heads: Some(nodes.clone()),
            },
            ContentSigner::random(),
        ));
        nodes.set_content_copy(content.clone());
        let diffs = Arc::new(PluginDiffService::new(
            nodes.clone(),
            content.clone(),
            content.clone(),
        ));
        // The database area: the memory engine, a random in-memory KEK, the memory stores.
        let database_store = Arc::new(MemoryDatabaseStore::new(
            nodes.clone(),
            journal.clone(),
            typed.clone(),
        ));
        let parts = DatabaseParts {
            engines: Engines::memory(),
            keys: Arc::new(TenantKeys::new(
                Arc::new(MemoryTenantKeyStore::new()),
                Arc::new(LocalKekWrapper::from_bytes(&rand::random())),
            )),
            store: database_store.clone(),
            typed: typed.clone(),
            // The column store of the database store: a branch writes both under one lock.
            columns: database_store.columns(),
            masking: Arc::new(crate::privacy::RecordingMaskingRules::new()),
            grants: Arc::new(crate::databases::access::grants::MemoryGrantStore::new(
                nodes.clone(),
                journal.clone(),
                typed.clone(),
                database_store.clone(),
            )),
            queries: Arc::new(crate::databases::query::MemoryQueryLog::new()),
        };
        let agents: Arc<dyn AgentStore> = Arc::new(MemoryAgentStore::new(area.clone()));
        let (providers, databases) = build_databases(
            nodes.clone(),
            (authz.clone(), Arc::new(NoFreshness)),
            tenants.clone(),
            agents.clone(),
            &parts,
        )
        .expect("the database provider registers");
        let app_parts = crate::apps::AppParts::memory(Some(journal.clone()));
        let secret_store = app_parts.secrets.clone();
        let metering = app_parts.metering.clone();
        let apps = crate::apps::build(
            nodes.clone(),
            authz.clone(),
            tenants.clone(),
            typed.clone(),
            &providers,
            app_parts,
            crate::apps::AppContent {
                transfers: content.clone(),
                blobs: blobs.clone(),
                versions: content.clone(),
            },
        )
        .expect("the web app provider registers");
        let mut telemetry = crate::telemetry::query::TelemetryService::memory(
            (*parts.keys).clone(),
            apps.usage().clone(),
            Some(journal.clone()),
        );
        telemetry.configure_visits(apps.store().clone(), tenants.clone(), None);
        tenants.set_raw_copy_cleanup(telemetry.raw_copies.clone());
        let telemetry = Arc::new(telemetry);
        // Deployments write the suggestions of their privacy file into it (card O-2).
        apps.set_privacy_suggestions(telemetry.suggestions());
        // App secrets (card W-4), sealed with the tenant keys.
        apps.set_secrets(crate::apps::secrets::AppSecrets::new(
            secret_store,
            parts.keys.clone(),
        ));
        apps.set_heal_audit(audit.clone());
        apps.deps().events.set_audit(audit.clone());
        // Issues (card X-1): the provider `ruum.issue` next to the others, over the memory
        // node, typed-node and journal stores.
        let issues = crate::issues::build(
            typed.clone(),
            &providers,
            &apps,
            Arc::new(crate::issues::memory::MemoryIssueStore::new(
                nodes.clone(),
                typed.clone(),
                journal.clone(),
            )),
        )
        .expect("the issue provider registers");
        // Reveal-request emails go through the area's mailer in memory (sent at once).
        issues.set_mailer(area.deps.mailer.clone());
        issues.set_events(Arc::new(crate::telemetry::errors::EventReader::new(
            telemetry.store().clone(),
        )));
        let pub_store = Arc::new(crate::publication::memory::MemoryPublicationStore::new(
            nodes.clone(),
            apps.store().clone(),
            authz.clone(),
            journal.clone(),
        ));
        nodes.set_publications(pub_store.clone());
        apps.store()
            .set_publication_cleanup(Some(pub_store.clone()), authz.clone());
        let publications = Arc::new(crate::publication::PublicationService::new(
            crate::publication::PublicationDeps {
                nodes: nodes.clone(),
                authz: authz.clone(),
                tenants: tenants.clone(),
                apps: apps.store().clone(),
                databases: databases.clone(),
                providers: providers.clone(),
                store: pub_store,
            },
        ));
        let idempotency = Arc::new(MemoryIdempotencyStore::default());
        let handles = MemoryHandles {
            mailer,
            idempotency: idempotency.clone(),
            authz: authz.clone(),
            journal: journal.clone(),
            nodes: nodes.clone(),
            content: content.clone(),
            typed: typed.clone(),
            databases: database_store,
            gateway_invalidations: gateway_invalidations.clone(),
        };
        let services = Self {
            tenants,
            identity: Arc::new(MemoryIdentityStore::new(area.clone())),
            oidc: Arc::new(MemoryOidcClient::default()),
            tokens,
            agents,
            oauth: Arc::new(MemoryOAuthServer::new(area)),
            nodes,
            blobs,
            transfers: content.clone(),
            versions: content,
            diffs,
            tags,
            authz,
            freshness: Arc::new(NoFreshness),
            sharing,
            journal,
            search,
            audit,
            idempotency,
            database_engines: parts.engines,
            tenant_keys: parts.keys,
            typed_nodes: typed,
            providers,
            databases,
            usage: Arc::new(crate::usage::UsageService::new(metering, apps.clone())),
            apps,
            sandboxes: None,
            workload_tokens: None,
            app_user_tokens: None,
            app_keys: None,
            runtime_peers: None,
            app_calls: Arc::default(),
            app_jobs: None,
            telemetry,
            templates: Arc::new(crate::templates::TemplateService::empty()),
            issues,
            template_setups: Arc::new(crate::templates::setup::MemorySetupStore::new(Some(
                handles.journal.clone(),
            ))),
            publications,
            public_query_limiter: Arc::new(crate::databases::query::MemoryPublicQueryLimiter::new()),
            gateway_feed: Arc::new(GatewayFeed::new(gateway_invalidations)),
        };
        (services, handles)
    }
}
