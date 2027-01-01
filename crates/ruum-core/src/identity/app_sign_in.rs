//! The sign-in on an app origin (card G-1a; `contracts/apps/gateway.openapi.yaml`, "Sign-in on an
//! app origin"; design 9.5).
//!
//! The apps domain is another registered domain, so the platform session cookie never reaches
//! an app origin. The gateway runs a short code flow with the platform:
//!
//! 1. `/.ruum/v1/auth/start` on the app origin: the gateway signs a state (bound to the host and
//!    `return_to`) and sends the browser to the platform's `loginStart` with the app audience
//!    (`app_tenant`, `app_id`, `app_deployment`, `app_state`).
//! 2. The platform checks that the app and the deployment exist and serve, builds the host from
//!    its own records, and issues a one-time code ([`NewAppCode`]) to the signed-in user, bound to
//!    the user, the platform session, the app node, the environment, the deployment of a preview
//!    and the state. It sends the browser only to `https://<that host>/.ruum/v1/auth/callback`,
//!    with the code in the body of a `POST` (card GATEWAY-3).
//! 3. `/.ruum/v1/auth/callback`: the gateway checks its state and redeems the code through the
//!    core's internal listener ([`super::IdentityStore::redeem_app_code`]): once, within
//!    [`APP_CODE_SECONDS`], only for the same binding and state. The result is an app session
//!    ([`AppSession`]); the cookie `__Host-ruum_app` holds its secret, never a token.
//!
//! An app session is refused by every other app, environment and preview
//! ([`AppSession::serves`]); it ends after [`APP_SESSION_HOURS`], at logout, and with the platform
//! session it came from (signing out of Ruum ends it at once; the gateway caches a check at most
//! a few seconds).

use crate::ids::{NodeId, TenantId, UserId};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

/// How long a sign-in code may be redeemed.
pub const APP_CODE_SECONDS: i64 = 60;
/// How long an app session lives (the `Max-Age` of `__Host-ruum_app`).
pub const APP_SESSION_HOURS: i64 = 12;
/// The longest state of the gateway that the platform takes.
pub const APP_STATE_MAX: usize = 2048;

/// The environment of an app origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppEnv {
    Live,
    Preview,
}

impl AppEnv {
    pub fn as_str(self) -> &'static str {
        match self {
            AppEnv::Live => "live",
            AppEnv::Preview => "preview",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "live" => Some(AppEnv::Live),
            "preview" => Some(AppEnv::Preview),
            _ => None,
        }
    }
}

/// What an app session (and a sign-in code) is bound to: the app node, the environment and, for
/// a preview, the deployment. A live session survives a publish; a preview session opens only
/// its own preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AppBinding {
    pub tenant_id: TenantId,
    pub app_id: NodeId,
    pub environment: AppEnv,
    /// The preview; `None` for the live app.
    pub deployment_id: Option<Uuid>,
}

impl AppBinding {
    /// The binding of a live app.
    pub fn live(tenant_id: TenantId, app_id: NodeId) -> Self {
        Self {
            tenant_id,
            app_id,
            environment: AppEnv::Live,
            deployment_id: None,
        }
    }

    /// The binding of a preview deployment.
    pub fn preview(tenant_id: TenantId, app_id: NodeId, deployment: Uuid) -> Self {
        Self {
            tenant_id,
            app_id,
            environment: AppEnv::Preview,
            deployment_id: Some(deployment),
        }
    }

    /// The binding of an environment: the deployment is kept only for a preview.
    pub fn of(tenant_id: TenantId, app_id: NodeId, environment: AppEnv, deployment: Uuid) -> Self {
        match environment {
            AppEnv::Live => Self::live(tenant_id, app_id),
            AppEnv::Preview => Self::preview(tenant_id, app_id, deployment),
        }
    }
}

/// A new sign-in code (the platform side of the code flow).
#[derive(Clone, Debug)]
pub struct NewAppCode {
    pub binding: AppBinding,
    pub user: UserId,
    /// The platform session of the request; the app session ends with it.
    pub platform_session: Uuid,
    /// The gateway's state (only its SHA-256 is stored).
    pub state: String,
}

/// A session of an app origin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSession {
    pub id: Uuid,
    pub binding: AppBinding,
    pub user_id: UserId,
    pub platform_session_id: Uuid,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

impl AppSession {
    /// Whether the session may open `binding`: the same tenant, app node and environment, and
    /// for a preview the same deployment.
    pub fn serves(&self, binding: &AppBinding) -> bool {
        self.binding == *binding
    }
}

/// The SHA-256 of a gateway state.
pub fn state_hash(state: &str) -> [u8; 32] {
    super::secret::sha256(&format!("ruum-app-state\0{state}"))
}

/// Whether `state` has the form the platform takes: 1 to [`APP_STATE_MAX`] characters of
/// base64url and `.` (a compact JWS).
pub fn valid_state(state: &str) -> bool {
    !state.is_empty()
        && state.len() <= APP_STATE_MAX
        && state
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// The pairwise subject of a principal (a person or an agent) for one app (design 9.4 and 9.6):
/// `pairwise:<22 characters of base64url>`, stable for this app and different for every other
/// app, so two apps cannot join their user lists. `key` is the tenant's pseudonym key (the core
/// holds it; the gateway never does), so the subject moves with a tenant export.
pub fn pairwise(key: &[u8; 32], app: NodeId, principal: Uuid) -> String {
    use base64::Engine as _;
    let mut msg = Vec::with_capacity(48);
    msg.extend_from_slice(b"ruum-app-pairwise\0");
    msg.extend_from_slice(app.0.as_bytes());
    msg.extend_from_slice(principal.as_bytes());
    let digest = blake3::keyed_hash(key, &msg);
    format!(
        "pairwise:{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&digest.as_bytes()[..16])
    )
}

/// The small internal API between the app gateway and the core (`ruum-api`'s internal listener,
/// `RUUM_INTERNAL_BIND`, never reachable from the internet). JSON bodies of `POST` requests
/// under `/internal/gateway/v1/`. The gateway holds no tenant keys and no general system access:
/// it asks these narrow questions instead.
pub mod wire {
    use super::{AppBinding, AppEnv};
    use crate::ids::{NodeId, TenantId};
    use serde::{Deserialize, Serialize};
    use uuid::Uuid;

    /// The path prefix of the gateway's internal API.
    pub const PREFIX: &str = "/internal/gateway/v1";

    /// `POST /deployment`: what the gateway needs about the deployment a host resolved to.
    #[derive(Clone, Debug, Serialize, Deserialize)]
    pub struct DeploymentQuery {
        pub tenant_id: TenantId,
        pub app_id: NodeId,
        pub deployment_id: Uuid,
    }

    fn default_telemetry_mode() -> String {
        "privacy".into()
    }

    fn default_widget_position() -> String {
        "bottom_right".into()
    }

    /// `POST /live-deployment`: what the gateway needs about the live deployment of an app
    /// resolved from a custom domain (card W-5: `ruum_app_domain_lookup` returns only
    /// `(tenant_id, app_node_id)`).
    #[derive(Clone, Debug, Serialize, Deserialize)]
    pub struct LiveDeploymentQuery {
        pub tenant_id: TenantId,
        pub app_id: NodeId,
    }

    /// The answer of `POST /live-deployment` (`404` when the app has no live serving deployment
    /// or is in the trash).
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct LiveDeploymentInfo {
        pub deployment_id: Uuid,
        pub tenant_slug: String,
        pub info: DeploymentInfo,
    }

    /// `POST /domain/activate`: notifies the core when a `pending_certificate` custom domain
    /// receives its first HTTPS request through the edge (card W-5).
    #[derive(Clone, Debug, Serialize, Deserialize)]
    pub struct ActivateDomainQuery {
        pub host: String,
    }

    /// The answer of `POST /domain/activate` (`404` when no pending-certificate domain matches).
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ActivateDomainAnswer {
        pub tenant_id: TenantId,
        pub app_id: NodeId,
    }

    /// The answer of `POST /deployment` (`404` when the app or the deployment is gone).
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct DeploymentInfo {
        pub environment: AppEnv,
        /// `platform` or `public` (`AppSettings.access`).
        pub access: String,
        /// `Tenant.app_approval.public_apps`: a public app passes anonymous visitors only while
        /// this approval is current (backlog S-33).
        pub public_approved: bool,
        /// The active `public_role` of the app when this is a live deployment of an `access:
        /// public` app with `public_approved` true and the role is declared in the deployment's
        /// manifest (decision 0010, card PUBROLE-1). Absent in the answer of an older core:
        /// `None` (fail closed).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub public_role: Option<String>,
        /// The deployment serves: the live deployment of the app, or a ready preview that has not
        /// expired.
        pub serving: bool,
        /// The deployment runs in a sandbox (its manifest's `runtime` is not `static`): the
        /// gateway asks [`UpstreamQuery`] where its instance is (card G-1b). Absent in the answer
        /// of an older core: a static site.
        #[serde(default)]
        pub sandbox: bool,
        /// `privacy` or `full` (`AppSettings.telemetry_mode`; previews are always `full`, card
        /// G-2). Absent in the answer of an older core: `privacy`.
        #[serde(default = "default_telemetry_mode")]
        pub telemetry_mode: String,
        /// `AppSettings.report_widget.enabled` (card G-2). Absent in the answer of an older core:
        /// `false`.
        #[serde(default)]
        pub report_widget_enabled: bool,
        /// `AppSettings.report_widget.position` (card G-2). Absent in the answer of an older core:
        /// `bottom_right`.
        #[serde(default = "default_widget_position")]
        pub report_widget_position: String,
    }

    /// `POST /upstream`: where the instance of a sandbox deployment is (card G-1b). The core
    /// checks every value against its own deployment record: the tenant, the app and the
    /// environment of the deployment must match, or the answer is `not_running`.
    #[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
    pub struct UpstreamQuery {
        pub tenant_id: TenantId,
        pub app_id: NodeId,
        pub deployment_id: Uuid,
        pub environment: AppEnv,
    }

    /// The answer of `POST /upstream`.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "state", rename_all = "snake_case")]
    pub enum UpstreamAnswer {
        /// The instance runs at `url` (`http://<host>:<port>`, nothing else; the gateway refuses
        /// any other form).
        Ready { url: String },
        /// A cold start is under way: ask again.
        Starting,
        /// No instance runs and none can start (a static or unknown deployment, a deployment that
        /// does not serve, no sandbox directory).
        NotRunning,
        /// The instance ended by itself.
        Crashed,
        /// The workspace runs the most sandboxes it may at once (card LIM-1): nothing started.
        /// A gateway of a release before LIM-1 does not know this answer and shows its
        /// "not available" page.
        OverLimit,
    }

    /// [`UpstreamAnswer`] with who is at fault (card PUBLISH-2, RELIABILITY-6): the body of the
    /// answer of `POST /upstream`. The field is added to the object of the answer, so a gateway
    /// of an earlier release reads the answer as before.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct UpstreamTold {
        #[serde(flatten)]
        pub answer: UpstreamAnswer,
        /// The platform stopped the instance, or could not start, wake or find it: the gateway
        /// shows the page and does not count an error of the app (the automatic rollback).
        /// Absent in the answer of an older core: `false`, counted as before.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        pub platform_fault: bool,
    }

    impl From<UpstreamAnswer> for UpstreamTold {
        fn from(answer: UpstreamAnswer) -> Self {
            Self {
                answer,
                platform_fault: false,
            }
        }
    }

    /// `POST /static/file`: the file of a request path of a static site (decision 0008-4). The
    /// gateway holds no object store key: the core checks the deployment like
    /// [`DeploymentQuery`] (it must serve and be static), looks the path up in the site's
    /// index and signs a short-lived link to that one object.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct StaticFileQuery {
        pub tenant_id: TenantId,
        pub app_id: NodeId,
        pub deployment_id: Uuid,
        /// The request path without its leading `/` (the gateway's `request_path`).
        pub path: String,
        /// A browser navigation (`spa_fallback` answers only those).
        pub navigation: bool,
    }

    /// The header that marks the core's own "no such file" answer of `POST /static/file`. A
    /// `404` without it (a core of an earlier release, which has no such route) is an error for
    /// the gateway, never "not found" (Kimi k14i6, 1).
    pub const STATIC_MISSING_HEADER: &str = "ruum-static-file";

    /// The answer of `POST /static/file` (`404` with [`STATIC_MISSING_HEADER`]`: missing` when the
    /// deployment does not serve a static site or no file matches; `503` when the core has no
    /// static store that can sign links).
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct StaticFileLink {
        /// The BLAKE3 hash of the file (lower-case hex), the `ETag`.
        pub hash: String,
        pub size: u64,
        /// The `Content-Type`.
        #[serde(rename = "type")]
        pub media_type: String,
        /// A link that reads the file's object with `GET`, valid for a minute.
        pub url: String,
    }

    /// `POST /redeem`: redeem a sign-in code for an app session.
    #[derive(Clone, Debug, Serialize, Deserialize)]
    pub struct RedeemRequest {
        pub binding: AppBinding,
        pub code: String,
        pub state: String,
    }

    /// The answer of `POST /redeem` (`400` for any refused code).
    #[derive(Clone, Debug, Serialize, Deserialize)]
    pub struct RedeemResponse {
        /// The secret of the cookie `__Host-ruum_app`.
        pub session: String,
        /// Seconds until the session expires (the cookie's `Max-Age`).
        pub max_age: i64,
    }

    /// `POST /session`: the check of an app session for one request.
    #[derive(Clone, Debug, Serialize, Deserialize)]
    pub struct SessionRequest {
        pub binding: AppBinding,
        pub session: String,
    }

    /// The answer of `POST /session` (`404` when the session is not live or serves another app,
    /// environment or preview).
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct SessionInfo {
        /// The pairwise subject of the person for this app.
        pub sub: String,
        /// `use` on the app node (live) or `open_preview` (preview).
        pub allowed: bool,
        /// The active app roles of the person (card B-2; empty until it is merged).
        pub roles: Vec<String>,
        /// The workspace itself admitted the person (card W-3c): `allowed`, and not only
        /// through the `user:*` grant of a `signed_in` publication, which every account holds.
        /// Only the visitor counts of the automatic rollback read it: a person who is not
        /// admitted counts together with the anonymous visitors. An older core does not send
        /// it, so it is `false` then (the safe side: no named visitors).
        #[serde(default)]
        pub admitted: bool,
        /// The ID of the sign-in to the app, by which the feed of changes names it when it ends
        /// (card GW-FEED). It opens nothing. An older core does not send it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub session_id: Option<uuid::Uuid>,
    }

    /// `POST /session/end`: logout on the app origin.
    #[derive(Clone, Debug, Serialize, Deserialize)]
    pub struct EndSessionRequest {
        pub tenant_id: TenantId,
        pub session: String,
    }

    /// `POST /agent`: a bearer token that the gateway got on an app origin.
    #[derive(Clone, Debug, Serialize, Deserialize)]
    pub struct AgentRequest {
        pub binding: AppBinding,
        pub token: String,
    }

    /// The answer of `POST /agent`.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    pub enum AgentAnswer {
        /// An agent token of the audience `ruumapps` (decision 0006-10).
        Agent {
            /// `open_preview` through its user and its scope, in the host's tenant.
            allowed: bool,
            /// The pairwise subject of the agent for this app.
            sub: String,
            /// The pairwise subject of its user for this app.
            on_behalf_of: String,
        },
        /// A credential of the platform that is not an agent token for apps (another audience
        /// or type): refused, never passed to the app.
        Platform,
        /// Not a platform credential: the app's own scheme, passed to the app unchanged.
        Foreign,
    }

    /// The kind of a browser telemetry event (`BrowserEvent.kind` of `gateway.openapi.yaml`).
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum BrowserEventKind {
        Error,
        UnhandledRejection,
        ConsoleError,
        FailedRequest,
        WebVital,
        Breadcrumb,
    }

    impl BrowserEventKind {
        pub fn as_str(self) -> &'static str {
            match self {
                BrowserEventKind::Error => "error",
                BrowserEventKind::UnhandledRejection => "unhandled_rejection",
                BrowserEventKind::ConsoleError => "console_error",
                BrowserEventKind::FailedRequest => "failed_request",
                BrowserEventKind::WebVital => "web_vital",
                BrowserEventKind::Breadcrumb => "breadcrumb",
            }
        }
    }

    /// A Core Web Vital name (`BrowserEvent.web_vital.name` of `gateway.openapi.yaml`).
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub enum WebVitalName {
        #[serde(rename = "LCP")]
        Lcp,
        #[serde(rename = "INP")]
        Inp,
        #[serde(rename = "CLS")]
        Cls,
        #[serde(rename = "FCP")]
        Fcp,
        #[serde(rename = "TTFB")]
        Ttfb,
    }

    impl WebVitalName {
        /// The telemetry metric name (matches `ruum_core::telemetry::query::SERIES`).
        pub fn metric_name(self) -> &'static str {
            match self {
                WebVitalName::Lcp => "browser.web_vitals.lcp",
                WebVitalName::Inp => "browser.web_vitals.inp",
                WebVitalName::Cls => "browser.web_vitals.cls",
                WebVitalName::Fcp => "browser.web_vitals.fcp",
                WebVitalName::Ttfb => "browser.web_vitals.ttfb",
            }
        }
    }

    /// A Core Web Vital reading (`BrowserEvent.web_vital`).
    #[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
    pub struct WebVitalWire {
        pub name: WebVitalName,
        pub value: f64,
    }

    /// A field value of a browser event (`string | number | boolean | null`). No `Debug`, so a
    /// raw value never ends up in a log by accident.
    #[derive(Clone, PartialEq, Serialize, Deserialize)]
    #[serde(untagged)]
    pub enum BrowserFieldValue {
        Bool(bool),
        Int(i64),
        Float(f64),
        Str(String),
        Null,
    }

    /// One cleaned browser event sent from the gateway to the core (`POST /telemetry`, card G-2).
    /// No `Debug`, so raw event text never reaches logs.
    #[derive(Clone, PartialEq, Serialize, Deserialize)]
    pub struct BrowserEventWire {
        pub kind: BrowserEventKind,
        #[serde(with = "time::serde::rfc3339")]
        pub at: time::OffsetDateTime,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub route: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub template: Option<String>,
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        pub fields: std::collections::BTreeMap<String, BrowserFieldValue>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub stack: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub web_vital: Option<WebVitalWire>,
        /// A trace that the page proved to the gateway (card CONSENT-1); `None` otherwise.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub trace_id: Option<String>,
    }

    /// `POST /telemetry`: a cleaned browser telemetry batch from the app gateway (card G-2).
    /// Authenticated by the gateway's bearer credential; the core checks the deployment and runs
    /// the telemetry privacy pipeline before storage. No `Debug`.
    #[derive(Clone, Serialize, Deserialize)]
    pub struct BrowserTelemetryRequest {
        pub tenant_id: TenantId,
        pub app_id: NodeId,
        pub deployment_id: Uuid,
        pub environment: AppEnv,
        /// The resolved host of this app. Older gateways omit it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub app_host: Option<String>,
        /// The coarse browser family from the User-Agent (`Chrome`, `Firefox`, `Safari`,
        /// `Edge`); the full User-Agent never leaves the gateway. Older gateways omit it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub browser: Option<String>,
        /// The ID of the page (a hash of the page's code, made by the gateway).
        pub visit: String,
        /// The gateway-verified pairwise user subject (from the session), or
        /// `anonymous:<the ID of `visit`>`.
        pub user: String,
        /// The visit as a UUID (another hash of the page's code), sent with a
        /// signed-in visitor's batch: the core keeps the raw copy of its `personal` values under
        /// this visit and `user`, the subject the core's own session check gave the gateway
        /// (card G-4, backlog T-168). Older gateways omit it: no raw copy.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub visit_id: Option<Uuid>,
        pub events: Vec<BrowserEventWire>,
    }

    /// The answer of `POST /telemetry` (`202 Accepted`).
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct BrowserTelemetryResponse {
        pub accepted: u64,
        pub dropped: u64,
        /// The locators of the records that got a raw copy (card G-4): the gateway keeps them
        /// in its visit map, so a report attaches only records of the reporter's own visit.
        /// Absent from an older core.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub records: Vec<crate::telemetry::raw_copy::RecordId>,
    }

    /// The visit of a report (card G-4): what the gateway knows of the reporter's visit, from
    /// its own cookies and visit map, never from a client value. No `Debug`: it holds the app
    /// session secret.
    #[derive(Clone, Serialize, Deserialize)]
    pub struct ReportVisitWire {
        pub tenant_id: TenantId,
        pub app_id: NodeId,
        pub deployment_id: Uuid,
        pub environment: AppEnv,
        /// The app session secret of a signed-in reporter; the core finds the person and the
        /// pairwise subject in its own session store.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub session: Option<String>,
        /// The anonymous subject of the visit (`anonymous:<22>`) when nobody is signed in.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub anonymous: Option<String>,
        /// The hashed visit of browser records (`v_<22>`, `ruum.visit`).
        pub visit: String,
        /// The visit as a UUID: the raw copies of the visit are kept under it.
        pub visit_id: Uuid,
        /// The traces the page proved to the gateway on this app (at most 64).
        #[serde(default)]
        pub traces: Vec<String>,
        /// The raw-copy locators of the visit's records from the gateway's visit map.
        #[serde(default)]
        pub records: Vec<crate::telemetry::raw_copy::RecordId>,
    }

    /// `POST /reports/app`: the name of the app for the report page (card G-4).
    #[derive(Clone, Debug, Serialize, Deserialize)]
    pub struct ReportAppQuery {
        pub tenant_id: TenantId,
        pub app_id: NodeId,
        pub deployment_id: Uuid,
    }

    /// The answer of `POST /reports/app` (`404` when the app or the deployment does not serve).
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ReportAppInfo {
        /// Untrusted text.
        pub app_name: String,
    }

    /// One `personal` field of a preview record (`ReportPreview.records[*].personal_fields`).
    /// No `Debug`: it holds the reporter's own value.
    #[derive(Clone, PartialEq, Serialize, Deserialize)]
    pub struct ReportPreviewField {
        pub field: String,
        pub value: Option<String>,
        /// What the app's logs keep of free text or an address from the reporter's own browser:
        /// the text with stand-ins. Absent for a field that is one stand-in, for a server's
        /// record, and from an older core (review T-5, PV-4).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub stored: Option<String>,
    }

    /// One record of a preview. No `Debug`.
    #[derive(Clone, PartialEq, Serialize, Deserialize)]
    pub struct ReportPreviewRecord {
        /// The page sends it back with the report ([`AppReportWire::records`]). Absent from an
        /// older core.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub id: Option<String>,
        #[serde(with = "time::serde::rfc3339")]
        pub at: time::OffsetDateTime,
        pub level: String,
        pub template: Option<String>,
        pub personal_fields: Vec<ReportPreviewField>,
    }

    /// The answer of `POST /reports/preview`: `ReportPreview` of `gateway.openapi.yaml`.
    #[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct ReportPreviewWire {
        pub raw_copy: bool,
        pub records_without_personal_fields: u64,
        /// The visit can have more records than these. False from an older core.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        pub may_have_more: bool,
        pub records: Vec<ReportPreviewRecord>,
    }

    /// `POST /reports/file`: a report with the reporter's choices (card G-4). No `Debug`: it
    /// holds the session secret and the reporter's e-mail.
    #[derive(Clone, Serialize, Deserialize)]
    pub struct AppReportWire {
        pub visit: ReportVisitWire,
        pub description: String,
        /// `route`, `browser`, `screen`, `app_version` as the reporter saw them (untrusted).
        #[serde(default)]
        pub context: serde_json::Value,
        /// Field name (or `*`) to `include`, `pseudonymise` or `remove`.
        #[serde(default)]
        pub choices: std::collections::BTreeMap<String, String>,
        #[serde(default = "attach_logs_default")]
        pub attach_logs: bool,
        /// The IDs of the preview records that the reporter saw: no other record with
        /// `personal` fields is attached. `None` from an older page or gateway: no value is
        /// included.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub records: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub email: Option<String>,
        /// The reference of a failed answer of Ruum's API (card ERR-1, ten Crockford base32
        /// characters).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error_reference: Option<String>,
    }

    /// `error.code` of a `503` of `POST /reports/file` that the core sends only when it stored
    /// nothing, so the gateway lets the reporter send the report again.
    pub const REPORT_NOT_STORED: &str = "report_not_stored";

    fn attach_logs_default() -> bool {
        true
    }

    /// The answer of `POST /reports/file` (`AppReportReceipt`). No `Debug`: the receipt token.
    #[derive(Clone, Serialize, Deserialize)]
    pub struct AppReportFiled {
        /// Only for a reporter who can see the issue in Ruum (a member or guest).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub issue_id: Option<Uuid>,
        /// Shown once to a reporter who is not a member or guest of the tenant.
        pub receipt_token: Option<String>,
    }

    /// `POST /app-binding`: checks a short-lived `app_binding` token (`typ: app_binding`, card
    /// B-3b) presented at the gateway edge against the called app `(tenant_id, app_id)`.
    #[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct AppBindingQuery {
        pub tenant_id: TenantId,
        pub app_id: NodeId,
        /// The raw `Authorization: Bearer` JWT (`typ: app_binding`). Never logged.
        pub token: String,
        /// A recheck of an open WebSocket or long answer: the core neither counts it against the
        /// caller's rate nor writes a telemetry row (review of B-3b, required change 2). The token
        /// may have ended, and the calling app may have a new release, since the call began; the
        /// right itself is checked as at the start (card LR-3).
        #[serde(default)]
        pub recheck: bool,
    }

    impl std::fmt::Debug for AppBindingQuery {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("AppBindingQuery")
                .field("tenant_id", &self.tenant_id)
                .field("app_id", &self.app_id)
                .field("token", &"[redacted]")
                .field("recheck", &self.recheck)
                .finish()
        }
    }

    /// Verified metadata of an app-to-app API binding call at the gateway edge (card B-3b).
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct AppBindingInfo {
        /// Calling principal UUID (live app node ID or preview deployment ID).
        pub caller_principal: Uuid,
        /// Calling app node ID.
        pub caller_app_id: NodeId,
        /// Declared API name on the called app.
        pub api: String,
        /// Verified effective scopes (non-empty).
        pub scopes: Vec<String>,
        /// Pairwise user subject for the called app, when delegated.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub on_behalf_of: Option<String>,
        /// Delegation chain (oldest first, at most 3), when delegated.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub chain: Vec<String>,
        /// Token expiry timestamp as Unix seconds (UTC).
        pub expires_at: i64,
    }

    /// The answer of `POST /app-binding`.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "state", rename_all = "snake_case")]
    pub enum AppBindingAnswer {
        Allowed(AppBindingInfo),
        /// Invalid signature, wrong `typ`/`iss`/`aud`/`tid`, expired token, or caller no longer
        /// serving (`401`).
        Unauthorized,
        /// Binding revoked, scope revoked/dropped, delegation not allowed, chain full, or API no
        /// longer external+http (`403`).
        Forbidden,
        /// The calling principal is over its rate of app-to-app checks (`429` with
        /// `Retry-After`; `crate::apps::call_rates`).
        RateLimited {
            retry_after: u64,
        },
    }

    /// `POST /partner-key`: resolves the state of a partner API key that the gateway found through
    /// the narrow lookup `ruum_partner_key_lookup` (card B-3a).
    #[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
    pub struct PartnerKeyQuery {
        pub tenant_id: TenantId,
        pub app_id: NodeId,
        pub key_id: Uuid,
    }

    /// The answer of `POST /partner-key` (`404` when no such key exists in `tenant_id`).
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct PartnerKeyInfo {
        pub key_id: Uuid,
        pub app_id: NodeId,
        pub name: String,
        pub api: String,
        pub scopes: Vec<String>,
        pub rate_limit_per_minute: u32,
        /// Expiry timestamp as Unix seconds (UTC).
        pub expires_at: i64,
        pub revoked: bool,
        /// True only when `app_id` matches the queried app, the app is not in the trash, the API
        /// is still declared in the live manifest as `external` + `http` with `partners` in
        /// `audience`, and at least one of the key's scopes is still declared on that API.
        pub api_open: bool,
    }

    /// One gateway's counts of one live deployment in one counting slot (card W-3c).
    ///
    /// The counts are **cumulative** for the slot: the gateway sends the same slot again with
    /// larger numbers, and the core keeps the largest value of each field. So a resent report
    /// (a lost answer, a partial failure) never counts twice.
    ///
    /// Only live deployments are reported; browser telemetry (`/.ruum/v1/telemetry`), 4xx client
    /// responses and gateway capacity/hold `503`s never count as errors.
    ///
    /// The rollback counts **visitors**, not requests: `sources` are the distinct people the
    /// workspace admitted (an app session with `use` on the app) and partner keys (keyed hashes
    /// kept in the gateway's memory only, never sent). All other visitors together are one
    /// visitor (`anonymous`): anonymous visitors have no credential the gateway can trust, and a
    /// signed-in outsider of a public app holds just any account. One visitor can neither force
    /// a rollback with many failing requests nor block one with many good requests.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct GatewayMetricSample {
        pub tenant_id: TenantId,
        pub app_id: NodeId,
        pub deployment_id: Uuid,
        /// The start of the gateway's counting slot of this deployment (its own clock).
        #[serde(with = "time::serde::rfc3339")]
        pub slot_at: time::OffsetDateTime,
        /// HTTP requests routed to this live deployment in the slot.
        pub requests: u64,
        /// Upstream `5xx` (`500..=599`) returned by the app's own handler.
        pub upstream_5xx: u64,
        /// Gateway `5xx` (`502`/`504`) because the upstream crashed, failed to connect/answer,
        /// or timed out (never for a request with a body).
        pub gateway_5xx: u64,
        /// Distinct admitted people and partner keys with a counted request in the slot.
        pub sources: u64,
        /// Distinct admitted people and partner keys that got a counted server error.
        pub error_sources: u64,
        /// Another visitor (anonymous, or a signed-in outsider) made a counted request.
        pub anonymous: bool,
        /// Another visitor (anonymous, or a signed-in outsider) got a counted server error.
        pub anonymous_error: bool,
        /// How many of `sources` are people (the rest are agents, partner keys and other apps).
        /// An older gateway sends nothing: `0`, so its counts never start a rollback.
        #[serde(default)]
        pub people: u64,
        /// People that got a `5xx` answer of the app itself (never `gateway_5xx`).
        #[serde(default)]
        pub error_people: u64,
    }

    /// The largest [`GatewayMetricsReport`] body the core takes (bytes of its JSON). The core
    /// answers `413` to a larger one; the gateway builds its reports by their serialized size,
    /// so it never sends one (Kimi round 7, finding 1).
    pub const MAX_METRICS_REPORT_BYTES: usize = 128 * 1024;
    /// The most samples in one [`GatewayMetricsReport`].
    pub const MAX_METRICS_REPORT_SAMPLES: usize = 500;

    /// `POST /metrics`: counts of live deployments flushed from `ruum-gateway` to the core
    /// (card W-3c). The core answers `204` when every sample was stored or skipped as invalid,
    /// `400` for a report it can never store, and `503` when a tenant's write failed (the
    /// gateway sends the same cumulative counts again).
    #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct GatewayMetricsReport {
        /// The sending gateway process (a new random ID at every start).
        pub gateway_id: Uuid,
        pub samples: Vec<GatewayMetricSample>,
    }

    /// The most items in one [`GatewayActivityReport`].
    pub const MAX_ACTIVITY_ITEMS: usize = 500;
    /// The largest [`GatewayActivityReport`] body the core takes (bytes of its JSON); a report of
    /// [`MAX_ACTIVITY_ITEMS`] items fits.
    pub const MAX_ACTIVITY_REPORT_BYTES: usize = 128 * 1024;
    /// Data older than this is no reason to keep an app awake: the gateway does not send it, and
    /// the core ignores it.
    pub const MAX_ACTIVITY_AGE_SECS: u64 = 300;

    /// How long the gateway waits for the answer to a [`GatewayActivityReport`], in seconds. The
    /// core gives up earlier and answers `503`.
    pub const ACTIVITY_TIMEOUT_SECS: u64 = 30;

    /// Data moved on an open connection (a WebSocket or a long body) of a sandbox deployment
    /// (card LR-2).
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ActivityItem {
        /// The deployment, as [`UpstreamQuery`] names it.
        #[serde(flatten)]
        pub of: UpstreamQuery,
        /// How long ago the last data moved, in whole seconds. An age and not a time, so the
        /// clocks of the gateway and the core may differ.
        pub age_secs: u64,
    }

    /// `POST /activity`: the deployments whose open connections moved data since the gateway's last
    /// report (card LR-2). It only keeps a running instance awake; it never starts or wakes one.
    /// The core answers `204` when it looked at every item, and `503` when it could not (the
    /// gateway sends the items again; a repeated item does no harm).
    #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct GatewayActivityReport {
        pub items: Vec<ActivityItem>,
    }

    #[cfg(test)]
    mod told_tests {
        use super::{UpstreamAnswer, UpstreamTold};
        use serde_json::json;

        /// Core and gateway roll out one after the other: each reads the other's answer.
        #[test]
        fn an_older_gateway_and_an_older_core_read_the_answer() {
            let told = UpstreamTold {
                answer: UpstreamAnswer::Crashed,
                platform_fault: true,
            };
            let wire = serde_json::to_value(&told).unwrap();
            assert_eq!(wire, json!({ "state": "crashed", "platform_fault": true }));
            assert_eq!(
                serde_json::from_value::<UpstreamAnswer>(wire.clone()).unwrap(),
                UpstreamAnswer::Crashed
            );
            assert_eq!(serde_json::from_value::<UpstreamTold>(wire).unwrap(), told);
            let ready = UpstreamAnswer::Ready {
                url: "http://10.0.0.7:3000".into(),
            };
            let old = serde_json::to_value(&ready).unwrap();
            assert_eq!(
                serde_json::from_value::<UpstreamTold>(old.clone()).unwrap(),
                ready.clone().into()
            );
            assert_eq!(
                serde_json::to_value(UpstreamTold::from(ready)).unwrap(),
                old
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_activity_report_fits_its_byte_limit() {
        let item = || wire::ActivityItem {
            of: wire::UpstreamQuery {
                tenant_id: TenantId(Uuid::now_v7()),
                app_id: NodeId(Uuid::now_v7()),
                deployment_id: Uuid::now_v7(),
                environment: AppEnv::Preview,
            },
            age_secs: wire::MAX_ACTIVITY_AGE_SECS,
        };
        let items = std::iter::repeat_with(item).take(wire::MAX_ACTIVITY_ITEMS);
        let report = wire::GatewayActivityReport {
            items: items.collect(),
        };
        let json = serde_json::to_vec(&report).unwrap();
        assert!(json.len() < wire::MAX_ACTIVITY_REPORT_BYTES);
        let back: wire::GatewayActivityReport = serde_json::from_slice(&json).unwrap();
        assert_eq!(back, report);
    }

    #[test]
    fn bindings_keep_the_deployment_only_for_previews() {
        let t = TenantId(Uuid::now_v7());
        let a = NodeId(Uuid::now_v7());
        let d = Uuid::now_v7();
        assert_eq!(AppBinding::of(t, a, AppEnv::Live, d).deployment_id, None);
        assert_eq!(
            AppBinding::of(t, a, AppEnv::Preview, d).deployment_id,
            Some(d)
        );
        let s = AppSession {
            id: Uuid::now_v7(),
            binding: AppBinding::preview(t, a, d),
            user_id: UserId(Uuid::now_v7()),
            platform_session_id: Uuid::now_v7(),
            created_at: crate::now(),
            expires_at: crate::now(),
        };
        assert!(s.serves(&AppBinding::preview(t, a, d)));
        assert!(!s.serves(&AppBinding::preview(t, a, Uuid::now_v7())));
        assert!(!s.serves(&AppBinding::live(t, a)));
        assert!(!s.serves(&AppBinding::preview(t, NodeId(Uuid::now_v7()), d)));
    }

    #[test]
    fn states_are_compact_and_bounded() {
        assert!(valid_state("eyJhbGc.eyJ4Ijox.c2ln-_"));
        assert!(!valid_state(""));
        assert!(!valid_state("a b"));
        assert!(!valid_state("a/b"));
        assert!(!valid_state(&"a".repeat(APP_STATE_MAX + 1)));
        assert_ne!(state_hash("a"), state_hash("b"));
    }

    #[test]
    fn pairwise_subjects_differ_per_app_and_fit_the_token_schema() {
        let key = [7u8; 32];
        let user = Uuid::now_v7();
        let a = NodeId(Uuid::now_v7());
        let b = NodeId(Uuid::now_v7());
        let sa = pairwise(&key, a, user);
        assert_eq!(sa, pairwise(&key, a, user));
        assert_ne!(sa, pairwise(&key, b, user));
        assert_ne!(sa, pairwise(&[8u8; 32], a, user));
        let id = sa.strip_prefix("pairwise:").unwrap();
        assert_eq!(id.len(), 22);
        assert!(
            id.bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        );
        assert!(!sa.contains(&user.to_string()));
    }
}

/// The conformance of the stores (memory and Postgres): one test per implementation.
#[cfg(test)]
mod conformance {
    use super::*;
    use crate::identity::VerifiedLogin;
    use crate::identity::tests::Area;

    async fn person(a: &Area, n: &str) -> (UserId, TenantId, Uuid) {
        let u = a
            .identity
            .upsert_from_login(&VerifiedLogin {
                issuer: "https://issuer.example".into(),
                subject: n.into(),
                email: Some(format!("{n}@example.test")),
                email_verified: true,
                name: None,
                id_token: None,
            })
            .await
            .unwrap();
        let (s, _) = a.identity.create_session(u.id, None).await.unwrap();
        (u.id, u.home_tenant_id, s.id)
    }

    async fn code(a: &Area, b: AppBinding, u: UserId, ps: Uuid) -> String {
        a.identity
            .create_app_code(NewAppCode {
                binding: b,
                user: u,
                platform_session: ps,
                state: "the-state".into(),
            })
            .await
            .unwrap()
    }

    async fn codes_are_bound_and_used_once(a: Area) {
        let (u, t, ps) = person(&a, "codes").await;
        let (app, dep) = (NodeId::new(), Uuid::now_v7());
        let b = AppBinding::preview(t, app, dep);
        // Another state, then the right one: the first try spent the code.
        let c = code(&a, b, u, ps).await;
        assert!(
            a.identity
                .redeem_app_code(&b, &c, "other")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            a.identity
                .redeem_app_code(&b, &c, "the-state")
                .await
                .unwrap()
                .is_none()
        );
        // Another preview, another app, the live app, another tenant.
        for other in [
            AppBinding::preview(t, app, Uuid::now_v7()),
            AppBinding::preview(t, NodeId::new(), dep),
            AppBinding::live(t, app),
            AppBinding::preview(TenantId::new(), app, dep),
        ] {
            let c = code(&a, b, u, ps).await;
            assert!(
                a.identity
                    .redeem_app_code(&other, &c, "the-state")
                    .await
                    .unwrap()
                    .is_none(),
                "{other:?}"
            );
        }
        // The right binding and state, once.
        let c = code(&a, b, u, ps).await;
        let (s, secret) = a
            .identity
            .redeem_app_code(&b, &c, "the-state")
            .await
            .unwrap()
            .expect("the code is redeemed");
        assert!(s.serves(&b) && s.user_id == u && s.platform_session_id == ps);
        let hours = (s.expires_at - s.created_at).whole_hours();
        assert_eq!(hours, APP_SESSION_HOURS);
        assert!(
            a.identity
                .redeem_app_code(&b, &c, "the-state")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            a.identity
                .redeem_app_code(&b, "made-up", "the-state")
                .await
                .unwrap()
                .is_none()
        );
        // The session, in its tenant only.
        let got = a.identity.app_session(t, &secret).await.unwrap().unwrap();
        assert_eq!(got, s);
        assert!(
            a.identity
                .app_session(TenantId::new(), &secret)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            a.identity
                .app_session(t, "made-up")
                .await
                .unwrap()
                .is_none()
        );
        // Logout ends it; ending it again is fine.
        a.identity.end_app_session(t, &secret).await.unwrap();
        a.identity.end_app_session(t, &secret).await.unwrap();
        assert!(a.identity.app_session(t, &secret).await.unwrap().is_none());
    }

    async fn app_sessions_end_with_the_platform_session(a: Area) {
        let (u, t, ps) = person(&a, "signout").await;
        let b = AppBinding::live(t, NodeId::new());
        let c = code(&a, b, u, ps).await;
        let (_, secret) = a
            .identity
            .redeem_app_code(&b, &c, "the-state")
            .await
            .unwrap()
            .unwrap();
        let pending = code(&a, b, u, ps).await;
        a.identity.end_session(u, ps).await.unwrap();
        assert!(a.identity.app_session(t, &secret).await.unwrap().is_none());
        // A code issued before the sign-out is refused, and no new code is issued.
        assert!(
            a.identity
                .redeem_app_code(&b, &pending, "the-state")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            a.identity
                .create_app_code(NewAppCode {
                    binding: b,
                    user: u,
                    platform_session: ps,
                    state: "s".into(),
                })
                .await
                .is_err()
        );
        // A code for another user's platform session is refused.
        let (_, _, other_ps) = person(&a, "someone-else").await;
        assert!(
            a.identity
                .create_app_code(NewAppCode {
                    binding: b,
                    user: u,
                    platform_session: other_ps,
                    state: "s".into(),
                })
                .await
                .is_err()
        );
    }

    async fn an_expired_code_is_refused(a: Area) {
        let Some(pool) = a.pool.clone() else {
            // The in-memory store has no clock to move; its expiry check is the same compare.
            return;
        };
        let (u, t, ps) = person(&a, "expired").await;
        let b = AppBinding::live(t, NodeId::new());
        let c = code(&a, b, u, ps).await;
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "update app_sign_in_codes set expires_at = now() - interval '1 second' \
             where tenant_id = $1",
        )
        .bind(t)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert!(
            a.identity
                .redeem_app_code(&b, &c, "the-state")
                .await
                .unwrap()
                .is_none()
        );
    }

    /// A code that is redeemed while the person signs out: it waits, and gets no session that the
    /// gateways would not hear the end of (card GW-FEED). Only Postgres has two at once.
    async fn a_code_waits_for_a_sign_out(a: Area) {
        let Some(pool) = a.pool.clone() else { return };
        let (u, t, ps) = person(&a, "race").await;
        let b = AppBinding::live(t, NodeId::new());
        let c = code(&a, b, u, ps).await;
        let mut sign_out = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *sign_out)
            .await
            .unwrap();
        sqlx::query("update sessions set ended_at = now() where id = $1")
            .bind(ps)
            .execute(&mut *sign_out)
            .await
            .unwrap();
        let identity = a.identity.clone();
        let redeem =
            tokio::spawn(async move { identity.redeem_app_code(&b, &c, "the-state").await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!redeem.is_finished(), "it does not wait for the sign-out");
        sign_out.commit().await.unwrap();
        assert!(redeem.await.unwrap().unwrap().is_none());
    }

    /// A sign-out works however often the person signed in to apps: it names a limited number of
    /// sign-ins for the gateways, and all of them have ended.
    async fn a_sign_out_with_very_many_sign_ins(a: Area) {
        use crate::gateway_invalidations::postgres::MAX_SIGN_OUT_ROWS;
        let Some(pool) = a.pool.clone() else { return };
        let (u, t, ps) = person(&a, "many").await;
        let b = AppBinding::live(t, NodeId::new());
        let c = code(&a, b, u, ps).await;
        let got = a.identity.redeem_app_code(&b, &c, "the-state").await;
        let (_, secret) = got.unwrap().unwrap();
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "insert into app_sessions (tenant_id, id, secret_hash, user_id, platform_session_id, \
             app_node_id, environment, expires_at) \
             select s.tenant_id, gen_random_uuid(), sha256(convert_to(i::text, 'UTF8')), s.user_id, \
             s.platform_session_id, s.app_node_id, s.environment, s.expires_at \
             from app_sessions s, generate_series(1, $2) i where s.platform_session_id = $1",
        )
        .bind(ps)
        .bind(MAX_SIGN_OUT_ROWS as i32 + 5)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();

        a.identity.end_session(u, ps).await.unwrap();
        assert!(a.identity.app_session(t, &secret).await.unwrap().is_none());
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        let named: i64 =
            sqlx::query_scalar("select count(*) from gateway_invalidations where tenant_id = $1")
                .bind(t)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        assert_eq!(named, MAX_SIGN_OUT_ROWS);
    }

    crate::conformance!(
        codes_are_bound_and_used_once,
        app_sessions_end_with_the_platform_session,
        a_code_waits_for_a_sign_out,
        a_sign_out_with_very_many_sign_ins,
        an_expired_code_is_refused,
    );
}
