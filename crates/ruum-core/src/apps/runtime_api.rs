//! The core side of the runtime API (card R-3; `contracts/apps/runtime.openapi.yaml`, decision
//! 0006-1 and 0006-10): the wire types of the core's internal routes for `ruum-runtime-api`
//! (`POST /internal/runtime/v1/...` on the internal listener, [`wire`]) and the service that
//! answers them ([`RuntimeApiService`]).
//!
//! The runtime API holds no tenant keys, no signing key and no database credential, so it asks
//! the core. It checks the app's token itself and then passes it on: every internal route takes
//! the app's workload token (or, for `content`, `children` and `principal`, its delegated token)
//! as `Authorization: Bearer`, and the core checks it again with the workload key
//! ([`RuntimeApiService::verify`]). The caller ([`wire::Caller`]) and the delegation of a
//! request come only from that token: a request without a valid token is refused `401`, and so
//! is one whose body names another caller than its token. So whoever reaches the core's internal
//! listener (the gateway, the edge, any pod that the network policy lets through) still acts
//! only as the app whose token it holds; the core never takes a principal or a tenant from
//! anything the app or a peer sent. Without a workload key (`Services::workload_tokens`), every
//! route refuses (fail closed). Every store read here filters by the caller's tenant.
//!
//! # The principal still serves
//!
//! [`RuntimeApiService::serving`]: the live principal (the app node ID) serves while its app
//! row exists, the token's deployment (`dep`) is the app's live deployment and is `live`, the
//! app node is not in the trash (read at once, without waiting for the provider hook), and the
//! app is not suspended; a preview principal (the deployment ID) serves while the deployment is
//! a ready preview of that app that has not expired (a superseded preview is no longer
//! `ready`). The runtime API keeps an answer for at most 3 seconds, so a trashed app, a replaced
//! live deployment and a stale preview stop within 5 seconds.
//!
//! # Bound content
//!
//! A read ([`RuntimeApiService::content`], [`RuntimeApiService::children`]) is allowed when all
//! of these hold, in this order:
//!
//! 1. The node exists in the caller's tenant ([`crate::nodes::NodeStore::ancestors`], no
//!    permission check): else `not_found`. A node of another tenant takes the same path and
//!    gets the same answer as a missing node.
//! 2. An active binding row of the principal (a `node` binding; with a delegated token only the
//!    rows it names that have `on_behalf_of_user`) has the node as its target, or one of the
//!    node's ancestors (the path from the node up to the root, bounded by the tree depth):
//!    else `denied` (`403`).
//! 3. SpiceDB says the app principal may `view` the node (`node:N#viewer@app:<principal>` on
//!    the target, inherited below a folder): else `denied`. So a binding whose tuple is gone
//!    stops at once, and so does a tuple without a row.
//! 4. The node is not in the trash (the node store answers a trashed node only to `manage`):
//!    else `not_found`.
//! 5. With a delegated token, the user (an agent: its user, within its scope) may `view` the
//!    node too ([`crate::authz::require`]): else `not_found` (or `denied` when the user sees it
//!    without the right). The user's right intersected with the binding.
//!
//! A listing with a delegated token keeps only the children the user may see: one bulk check
//! ([`crate::authz::Authz::check_bulk`]) per page of at most [`MAX_PAGE`] children, never one
//! call per child. Links are left out of listings (an app reads no link target).
//!
//! # Delegated tokens and the user
//!
//! The user token names the user by the pairwise subject of this app. The exchange maps it back
//! ([`RuntimeApiService::exchange`]): it pages through the people of the tenant (members and
//! guests, `list_members` with the context of the person who made the caller's deployment,
//! backlog P-69) and compares each one's pairwise subject, at most [`MAX_PEOPLE_SCANNED`]
//! people, and keeps what it found for [`SUBJECT_TTL`] (per tenant at most
//! [`SUBJECTS_PER_TENANT`] entries). The delegated token then carries the user as a **sealed
//! subject**: the platform user ID encrypted with a key that only the core has (AES-256 of one
//! block, the key derived from the tenant's pseudonym key and the app), formatted as a UUID. So
//! `on_behalf_of` has the UUID format of `delegated-token.schema.json`, the runtime API and the
//! app never see a platform user ID, and a read with the token needs no second lookup. The
//! agent of an `agent` actor is sealed the same way (`agent`).

use crate::Services;
use crate::actor::{Actor, Context, PrincipalKind, PrincipalRef};
use crate::apps::AppService;
use crate::apps::events::{self, AppEvents, EventLimits, PlainEvent, Published};
use crate::apps::run_gate::Refusal as NotServing;
use crate::apps::runtime_tokens::{Credential, Workload};
use crate::apps::store::Environment as RecordEnv;
use crate::apps::store::{AppRow, BindingKind, BindingQuery, BindingRow, DeploymentRow};
use crate::authz::{self, ObjectRef, Role, SubjectRef};
use crate::blobs::Content;
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::identity::app_sign_in::{AppEnv, pairwise};
use crate::ids::{AgentId, NodeId, PrincipalId, TenantId, UserId};
use crate::nodes::{ChildOrder, Node, NodeKind};
use crate::paging::{Cursor, PageRequest};
use aes_gcm::aes::Aes256;
use aes_gcm::aes::cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;
use wire::*;

#[cfg(test)]
mod tests;

/// The most items of a page of holders or children (the contract's `maximum`).
pub const MAX_PAGE: u32 = 200;
/// The binding rows of one principal that one read looks at (a manifest has at most 30).
const ROWS_PER_PRINCIPAL: u32 = 500;
/// The people one exchange looks at, at most.
pub const MAX_PEOPLE_SCANNED: usize = 20_000;
/// The people of one page of that scan.
const PEOPLE_PER_PAGE: u32 = 500;
/// The agents of one user that an exchange looks at, at most.
const MAX_AGENTS_SCANNED: u32 = 200;
/// How long a found pairwise subject is kept.
pub const SUBJECT_TTL: Duration = Duration::from_secs(600);
/// Kept subjects per tenant.
pub const SUBJECTS_PER_TENANT: usize = 4096;
/// Kept subjects in all; over it, the tenant with the most entries loses its oldest first.
pub const SUBJECTS_MAX: usize = 100_000;

/// The `Retry-After` of a publish into a full space, in seconds. Room comes when a receiver takes an
/// event, or when events grow old, so an earlier try would only cost.
const FULL_RETRY_AFTER: u64 = 60;
/// The `Retry-After` of a publish while the core still removes old events, in seconds: each try
/// removes about 4,000 rows.
const ROOM_RETRY_AFTER: u64 = 1;

/// The wire types of the core's internal routes for the runtime API.
pub mod wire {
    use crate::identity::app_sign_in::AppEnv;
    use crate::ids::{NodeId, TenantId};
    use serde::{Deserialize, Serialize};
    use uuid::Uuid;

    /// The path prefix of the runtime API's internal routes.
    pub const PREFIX: &str = "/internal/runtime/v1";

    /// The verified principal of a request: from the workload token (and for a delegated token,
    /// from its claims), as the runtime API checked it. Never from the app's request.
    #[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
    pub struct Caller {
        pub tenant_id: TenantId,
        pub app_id: NodeId,
        /// The app node ID (live) or the deployment ID (preview).
        pub principal: Uuid,
        /// The deployment the token was made for (`dep`; a preview's is its principal).
        pub deployment_id: Uuid,
        pub environment: AppEnv,
    }

    /// A binding of `AppSelf`.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct SelfBinding {
        pub name: String,
        /// `node`, `database_branch` or `api`.
        pub kind: String,
        pub target_node_id: NodeId,
        pub role: Option<String>,
        pub address: Option<String>,
    }

    /// `AppSelf` of the contract.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct AppSelf {
        pub app_id: NodeId,
        pub deployment_id: Uuid,
        pub environment: AppEnv,
        pub tenant_slug: String,
        pub bindings: Vec<SelfBinding>,
        pub roles: Vec<String>,
    }

    /// `POST /principal`: does the principal still serve, and who is it.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "state", rename_all = "snake_case")]
    pub enum PrincipalAnswer {
        Serving { app: AppSelf },
        Gone,
    }

    /// `POST /holders`: one page of the holders of a role.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct HoldersQuery {
        pub caller: Caller,
        pub role: String,
        pub cursor: Option<String>,
        pub limit: u32,
    }

    /// One holder (`AppUserPage.items`).
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Holder {
        pub sub: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        pub everyone: bool,
    }

    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "state", rename_all = "snake_case")]
    pub enum HoldersAnswer {
        Page {
            items: Vec<Holder>,
            next_cursor: Option<String>,
        },
        NoRole,
        BadCursor,
        Gone,
    }

    /// `POST /exchange`: the bindings a user may use through this app, and the sealed user.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ExchangeQuery {
        pub caller: Caller,
        /// The user token's `sub` (a pairwise subject, or `app:<id>` when `actor == "app"`).
        pub sub: String,
        /// `user`, `agent`, or `app` (when the app has a `delegate: true` API binding and the
        /// delegation chain has fewer than 3 hops; card B-3b + G-3).
        pub actor: String,
        /// The user token's `on_behalf_of` (the user of an agent or calling app).
        pub on_behalf_of: Option<String>,
        /// The user token's delegation `chain` (for `actor: app`; oldest first, at most 3).
        #[serde(default)]
        pub chain: Vec<String>,
        /// The user token's `jti`: the core grants one exchange per `jti` across every runtime
        /// API process and restart (Kimi review of run 14, R-3 finding 2).
        pub jti: String,
        /// The TCP peer address of the exchange request (card RT-GATE): the delegated token is
        /// bound to the sandbox instance at that address (its claim `ins`), so it works only
        /// from that instance, not from another replica of the same deployment.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub peer: Option<std::net::IpAddr>,
    }

    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "state", rename_all = "snake_case")]
    pub enum ExchangeAnswer {
        Granted {
            /// The names of the bindings with `on_behalf_of_user` or `delegate`, sorted.
            bindings: Vec<String>,
            /// The sealed user (see the module docs).
            user: Uuid,
            /// The sealed agent of an `agent` actor.
            agent: Option<Uuid>,
            /// The delegated token, signed by the core with the workload key.
            access_token: String,
        },
        /// No binding allows acting for the user (or delegation chain reached 3 hops).
        NoBinding,
        /// The token's subject is not a person (or agent) of the tenant.
        UnknownUser,
        /// The user token was exchanged before (by any runtime API process).
        Replayed,
        Gone,
    }

    /// What a delegated token allows: its bindings, sealed user (and agent), and chain.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Delegation {
        pub bindings: Vec<String>,
        pub user: Uuid,
        pub agent: Option<Uuid>,
        #[serde(default)]
        pub chain: Vec<String>,
        /// The sandbox instance the token is bound to (its claim `ins`, card RT-GATE); `None`
        /// for a token made before the binding.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub instance: Option<Uuid>,
    }

    /// `POST /call`: authorizes an internal gateway app-to-app call (card B-3b + G-3).
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ApiCallQuery {
        pub caller: Caller,
        pub binding: String,
        pub api: String,
        #[serde(default)]
        pub delegation: Option<Delegation>,
        /// The runtime API sends the call's final status back with the call's ticket
        /// (`POST /call-done`, card G-3c). A runtime API of an earlier release does not send
        /// it: the core then writes the call's telemetry row before the call, without a status,
        /// as before (rolling deploy, review of G-3c finding 3).
        #[serde(default)]
        pub status_after: bool,
        /// The held-call mark of the core's `starting` answer to the last question of the
        /// same call (card LIMITS-3, T-312, [`crate::apps::call_rates::held`]): a question
        /// with a valid mark does not count against the caller's rate again. A runtime API of
        /// an earlier release sends none (every question counts, as before).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub held: Option<crate::apps::call_rates::held::HeldCallMark>,
    }

    /// The answer of `POST /call`. A wire type, made once per call: the size of `Allowed` is
    /// no concern.
    #[allow(clippy::large_enum_variant)]
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "state", rename_all = "snake_case")]
    pub enum ApiCallAnswer {
        Allowed {
            target_app_id: NodeId,
            target_deployment_id: Uuid,
            tenant_slug: String,
            api: String,
            scopes: Vec<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            on_behalf_of: Option<String>,
            #[serde(default, skip_serializing_if = "Vec::is_empty")]
            chain: Vec<String>,
            /// Sandbox upstream URL when resolved via `SandboxDirectory`; `None` when the
            /// runtime API uses a fixed test upstream or no directory is configured.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            upstream_url: Option<String>,
            sandbox: bool,
            /// The `Ruum-User` of the call (`actor: app`, 60 s), signed by the core with the
            /// platform user-token key (review of B-3b, required change 3: the runtime API holds
            /// no private key). `None` from a core without the key: the runtime API answers
            /// `503`.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            user_token: Option<SignedUserToken>,
            /// The call's ticket (card G-3c): the runtime API sends it back with the call's
            /// final status (`POST /call-done`), and the core writes the called app's telemetry
            /// row then. `None` from a core before G-3c.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            ticket: Option<SignedCallTicket>,
        },
        /// The called app wakes or starts: ask again. `held` is the mark that the next
        /// question of this call sends (card LIMITS-3, [`crate::apps::call_rates::held`]);
        /// `None` from a core of an earlier release, or at the end of a chain (the next
        /// question counts against the rate, as before).
        Starting {
            #[serde(default, skip_serializing_if = "Option::is_none")]
            held: Option<crate::apps::call_rates::held::HeldCallMark>,
        },
        OverLimit,
        NotRunning,
        Denied,
        Gone,
        /// The caller is over its rate of app-to-app checks ([`crate::apps::call_rates`]); the
        /// edge answers `429` with `Retry-After: retry_after`.
        RateLimited {
            retry_after: u64,
        },
    }

    /// A signed `Ruum-User` JWT between the core and the runtime API: serialized as the plain
    /// token, never printed by `Debug`.
    #[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(transparent)]
    pub struct SignedUserToken(pub String);

    impl SignedUserToken {
        pub fn expose(&self) -> &str {
            &self.0
        }
    }

    impl std::fmt::Debug for SignedUserToken {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("SignedUserToken([redacted])")
        }
    }

    /// `POST /peer` (card RT-GATE): may the caller of the token send from `peer`, the TCP
    /// peer address that the runtime API saw? The caller comes only from the token.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct PeerQuery {
        pub caller: Caller,
        /// The peer address (`10.0.3.7`, `fd00::7`), never a header value.
        pub peer: std::net::IpAddr,
    }

    /// The answer of `POST /peer`. It names no other sandbox: a refusal never tells whose
    /// address the peer is.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "state", rename_all = "snake_case")]
    pub enum PeerAnswer {
        /// The driver's record has exactly the caller's sandbox at the address: the same
        /// tenant, app, deployment and environment.
        Admitted,
        /// Refused: an address of no running sandbox (also a stopped or replaced one), of
        /// another sandbox, of more than one sandbox, or no record at all (a core without a
        /// runtime driver that keeps one).
        Refused,
    }

    /// `POST /peer/tenant` (card RT-GATE; Kimi review of RT-GATE, finding 4): the tenant of the
    /// one sandbox at `peer`, for the per-tenant connection share of the runtime API's listener,
    /// which must know it before the first request (an idle connection carries no token). It
    /// takes no token and decides nothing: the answer only sorts connections into shares.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct PeerTenantQuery {
        /// The peer address, never a header value.
        pub peer: std::net::IpAddr,
    }

    /// The answer of `POST /peer/tenant`: the tenant ID only (no app, deployment or
    /// environment). `None`: no sandbox, more than one, or no record.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct PeerTenantAnswer {
        pub tenant: Option<TenantId>,
    }

    /// The signed ticket of one internal gateway call (card G-3c): serialized as the plain
    /// token, never printed by `Debug`. Only the core and the runtime API see it.
    #[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(transparent)]
    pub struct SignedCallTicket(pub String);

    impl SignedCallTicket {
        pub fn expose(&self) -> &str {
            &self.0
        }
    }

    impl std::fmt::Debug for SignedCallTicket {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("SignedCallTicket([redacted])")
        }
    }

    /// `POST /call-done` (card G-3c): the final status of an allowed internal gateway call, sent
    /// by the runtime API after the called app's answer or its failure. The core writes the
    /// call's one telemetry row from the ticket and this status.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ApiCallDone {
        pub caller: Caller,
        pub ticket: SignedCallTicket,
        /// The status the caller got: the called app's, or the internal gateway's own (`502`
        /// for an answer over the size cap or no answer, `504` past the deadline).
        pub status: u16,
    }

    /// The answer of `POST /call-done`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "state", rename_all = "snake_case")]
    pub enum ApiCallDoneAnswer {
        Recorded,
        /// The ticket is not valid, not the caller's, already used, or the status is not an
        /// HTTP status: nothing is written.
        Refused,
    }

    /// `POST /binding-token`: mints a short-lived `app_binding` token (card B-3b).
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct BindingTokenQuery {
        pub caller: Caller,
        pub binding: String,
        #[serde(default)]
        pub scopes: Option<Vec<String>>,
        #[serde(default)]
        pub delegation: Option<Delegation>,
    }

    /// The answer of `POST /binding-token`.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "state", rename_all = "snake_case")]
    pub enum BindingTokenAnswer {
        Issued {
            access_token: String,
            expires_in: i64,
            api: String,
            scopes: Vec<String>,
        },
        Denied,
        Gone,
        /// Over the caller's rate of app-to-app checks (`429`).
        RateLimited {
            retry_after: u64,
        },
    }

    /// `POST /content` and `POST /children`.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ReadQuery {
        pub caller: Caller,
        pub node_id: NodeId,
        pub delegation: Option<Delegation>,
        #[serde(default)]
        pub cursor: Option<String>,
        #[serde(default)]
        pub limit: Option<u32>,
    }

    /// One child (`BoundChildPage.items`).
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Child {
        pub node_id: NodeId,
        pub name: String,
        pub kind: String,
        pub size: Option<i64>,
        pub version_id: Option<Uuid>,
        pub updated_at: String,
    }

    /// `BoundChildPage`.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ChildPage {
        pub items: Vec<Child>,
        pub next_cursor: Option<String>,
    }

    /// Why a read is refused. The internal route answers it as a status: `404`, `403`, `410`
    /// (the principal no longer serves) and `400` (a bad cursor).
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum Refusal {
        NotFound,
        Denied,
        Gone,
        BadCursor,
    }

    impl Refusal {
        pub fn status(self) -> u16 {
            match self {
                Refusal::NotFound => 404,
                Refusal::Denied => 403,
                Refusal::Gone => 410,
                Refusal::BadCursor => 400,
            }
        }
    }

    /// `POST /topic`.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct TopicQuery {
        pub caller: Caller,
        pub topic: String,
    }

    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "state", rename_all = "snake_case")]
    pub enum TopicAnswer {
        Declared,
        Undeclared,
        Gone,
    }

    /// `POST /event` (card R-6b3): publishes an event. The caller and the delegation come only from
    /// the token.
    #[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct EventQuery {
        pub caller: Caller,
        pub topic: String,
        /// The JSON object as the app sent it.
        pub content: String,
        #[serde(default)]
        pub idempotency_key: Option<String>,
        /// The app's `traceparent`.
        #[serde(default)]
        pub trace: Option<String>,
        #[serde(default)]
        pub delegation: Option<Delegation>,
    }

    /// Without the content and the key.
    impl std::fmt::Debug for EventQuery {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("EventQuery")
                .field("caller", &self.caller)
                .field("topic", &self.topic)
                .field("len", &self.content.len())
                .finish_non_exhaustive()
        }
    }

    /// The answer of `POST /event`. Only `Accepted` stored something.
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "state", rename_all = "snake_case")]
    pub enum EventAnswer {
        /// Stored for each subscriber, or with none of them only counted.
        Accepted {
            event_id: Uuid,
            subscribers: u32,
        },
        /// The core's switch of events is off.
        Off,
        /// The live manifest does not name the topic, or the caller is a preview.
        Undeclared,
        /// The delegated token carries an agent.
        AgentDelegation,
        Gone,
        /// The content or the key is not what the contract allows.
        Invalid,
        KeyReused,
        /// More subscriptions match than one event may go to.
        TooManySubscribers,
        RateLimited {
            retry_after: u64,
        },
        /// The space has no room for more events.
        StorageFull {
            retry_after: u64,
        },
        /// The core still removes old events: the same publish again goes on with it.
        MakingRoom {
            retry_after: u64,
        },
    }
}

// ------------------------------------------------------------------------------- sealing

/// The key that seals the subjects of one app (`what`: `user` or `agent`).
pub fn sealing_key(tenant_key: &[u8; 32], app: NodeId, what: &str) -> [u8; 32] {
    let mut h = blake3::Hasher::new_derive_key("ruum runtime-api delegated subject v1");
    h.update(tenant_key);
    h.update(app.0.as_bytes());
    h.update(what.as_bytes());
    *h.finalize().as_bytes()
}

/// Seals `id` (one AES-256 block): a UUID-shaped value that only the core opens.
pub fn seal(key: &[u8; 32], id: Uuid) -> Uuid {
    let cipher = Aes256::new(&Array::from(*key));
    let mut block = Array::from(*id.as_bytes());
    cipher.encrypt_block(&mut block);
    Uuid::from_bytes(block.into())
}

/// Opens a value of [`seal`].
pub fn open(key: &[u8; 32], sealed: Uuid) -> Uuid {
    let cipher = Aes256::new(&Array::from(*key));
    let mut block = Array::from(*sealed.as_bytes());
    cipher.decrypt_block(&mut block);
    Uuid::from_bytes(block.into())
}

// ------------------------------------------------------------------------------- subjects

/// Kept subjects of one tenant: (app, pairwise subject) -> (platform ID, when found).
type TenantSubjects = HashMap<(NodeId, String), (Uuid, Instant)>;

#[derive(Default)]
struct Subjects {
    by_tenant: HashMap<TenantId, TenantSubjects>,
    total: usize,
}

impl Subjects {
    fn get(&self, tenant: TenantId, app: NodeId, sub: &str, now: Instant) -> Option<Uuid> {
        self.by_tenant
            .get(&tenant)?
            .get(&(app, sub.to_string()))
            .filter(|(_, at)| now.saturating_duration_since(*at) < SUBJECT_TTL)
            .map(|(id, _)| *id)
    }

    fn evict_oldest(&mut self, tenant: TenantId) {
        let Some(m) = self.by_tenant.get_mut(&tenant) else {
            return;
        };
        if let Some(k) = m
            .iter()
            .min_by_key(|(_, (_, at))| *at)
            .map(|(k, _)| k.clone())
        {
            m.remove(&k);
            self.total -= 1;
        }
        if m.is_empty() {
            self.by_tenant.remove(&tenant);
        }
    }

    fn put(&mut self, tenant: TenantId, app: NodeId, sub: &str, id: Uuid, now: Instant) {
        let len = self.by_tenant.get(&tenant).map_or(0, HashMap::len);
        if len >= SUBJECTS_PER_TENANT {
            if let Some(m) = self.by_tenant.get_mut(&tenant) {
                let before = m.len();
                m.retain(|_, (_, at)| now.saturating_duration_since(*at) < SUBJECT_TTL);
                self.total -= before - m.len();
            }
            if self.by_tenant.get(&tenant).map_or(0, HashMap::len) >= SUBJECTS_PER_TENANT {
                self.evict_oldest(tenant);
            }
        }
        while self.total >= SUBJECTS_MAX {
            let Some(largest) = self
                .by_tenant
                .iter()
                .max_by_key(|(_, m)| m.len())
                .map(|(t, _)| *t)
            else {
                break;
            };
            self.evict_oldest(largest);
        }
        let old = self
            .by_tenant
            .entry(tenant)
            .or_default()
            .insert((app, sub.to_string()), (id, now));
        if old.is_none() {
            self.total += 1;
        }
    }
}

// ------------------------------------------------------------------------------- the service

/// What a read found: the node, read as the app principal.
pub struct BoundNode {
    pub node: Node,
    pub app_ctx: Context,
}

/// The core service of the runtime API's internal routes (see the module docs).
#[derive(Clone)]
pub struct RuntimeApiService {
    s: Services,
    subjects: Arc<Mutex<Subjects>>,
}

/// The longest `jti` of a user token that an exchange takes (the gateway's are UUIDs).
pub const MAX_JTI_BYTES: usize = 128;

/// The context of the app principal: the actor is `app:<principal>`.
pub fn principal_ctx(c: &Caller) -> Context {
    Context {
        tenant: c.tenant_id,
        actor: Actor {
            actor: PrincipalRef {
                kind: PrincipalKind::App,
                id: PrincipalId(c.principal),
            },
            on_behalf_of: None,
        },
        scope: None,
        idempotency_key: None,
    }
}

fn app_subject(principal: Uuid) -> SubjectRef {
    SubjectRef::object(ObjectRef::new("app", principal))
}

fn record_env(e: AppEnv) -> RecordEnv {
    match e {
        AppEnv::Live => RecordEnv::Live,
        AppEnv::Preview => RecordEnv::Preview,
    }
}

/// The caller of a verified token.
pub fn caller_of(w: &Workload) -> Caller {
    Caller {
        tenant_id: w.tenant,
        app_id: w.app,
        principal: w.principal,
        deployment_id: w.deployment,
        environment: w.environment,
    }
}

/// The principal of a caller, as a token names it.
pub fn workload_of(c: &Caller) -> Workload {
    Workload {
        tenant: c.tenant_id,
        app: c.app_id,
        principal: c.principal,
        deployment: c.deployment_id,
        environment: c.environment,
    }
}

/// The caller and the delegation of a verified credential.
pub fn admitted(cred: &Credential) -> (Caller, Option<Delegation>) {
    match cred {
        Credential::Workload(w) => (caller_of(w), None),
        Credential::Delegated(d) => (
            caller_of(&d.caller),
            Some(Delegation {
                bindings: d.bindings.clone(),
                user: d.user,
                agent: d.agent,
                chain: d.chain.clone(),
                instance: d.instance,
            }),
        ),
    }
}

/// Whether a request body names the caller of its token: the caller of a route is always the
/// token's (`derived`), and a body that names another one is refused.
pub fn same_caller(derived: &Caller, sent: &Caller) -> bool {
    derived == sent
}

fn is_not_found(e: &Error) -> bool {
    matches!(e, Error::Api(a) if a.code == ErrorCode::NotFound)
}

/// Whether `topic` can be a topic of the API `api`: its name, or its name and a dot at the start
/// (`orders` and `orders.created` of `orders`). So two APIs never share a topic.
pub(crate) fn topic_of_api(api: &str, topic: &str) -> bool {
    topic
        .strip_prefix(api)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

/// The scope of `topic` in the list `topics` of an `events` API of `manifest`, or `None` when no API
/// names the topic. An API without a list (a version from before card EVT-A) has no topics.
fn topic_scope<'a>(manifest: &'a Value, topic: &str) -> Option<&'a str> {
    let apis = manifest.get("apis")?.as_object()?;
    apis.iter()
        .filter(|(name, api)| {
            api.get("protocol").and_then(Value::as_str) == Some("events")
                && topic_of_api(name, topic)
        })
        .find_map(|(_, api)| api.get("topics")?.get(topic)?.get("scope")?.as_str())
}

/// Whether `topic` belongs to an `events` API of `manifest` ([`topic_of_api`]), for a runtime API
/// whose switch of events is off: it answers `501` for such a topic and publishes nothing. The
/// publish itself asks the list `topics` (`topic_scope`).
pub fn topic_declared(manifest: &Value, topic: &str) -> bool {
    manifest
        .get("apis")
        .and_then(Value::as_object)
        .is_some_and(|apis| {
            apis.iter().any(|(name, api)| {
                api.get("protocol").and_then(Value::as_str) == Some("events")
                    && topic_of_api(name, topic)
            })
        })
}

/// The active binding rows of the caller's principal. The store filters by the caller's tenant
/// (its statement's `tenant_id = $1`; the mutation `runtime-api-tenant-filter-postgres` drops
/// it), the app and the principal; this keeps only rows of that app and principal.
pub async fn bound_rows(
    store: &dyn crate::apps::store::AppStore,
    c: &Caller,
) -> Result<Vec<BindingRow>> {
    store
        .list_bindings(
            c.tenant_id,
            &BindingQuery {
                app: Some(c.app_id),
                principal: Some(c.principal),
                active_only: true,
                limit: ROWS_PER_PRINCIPAL,
                ..Default::default()
            },
        )
        .await
        .map(|rows| {
            rows.into_iter()
                .filter(|r| {
                    r.principal_id == c.principal && r.app_node_id == c.app_id && r.is_active()
                })
                .collect()
        })
}

impl RuntimeApiService {
    pub fn new(s: &Services) -> Self {
        Self {
            s: s.clone(),
            subjects: Arc::default(),
        }
    }

    fn apps(&self) -> &Arc<AppService> {
        &self.s.apps
    }

    /// Raises the request's freshness floor to the tenant's newest relationship write, so a
    /// revoke made on another replica counts here at once.
    async fn fresh(&self, tenant: TenantId) -> Result<()> {
        if let Some(t) = self.s.freshness.tenant_token(tenant).await? {
            authz::raise_request_floor(&t);
        }
        Ok(())
    }

    /// Checks the app's token of an internal route (see the module docs): a workload token, or
    /// (when `delegated`) also a delegated token, of the core's workload key. `None` for a bad
    /// token and when the core has no workload key. Log lines name the reason, never a value.
    pub fn verify(&self, token: &str, delegated: bool) -> Option<(Caller, Option<Delegation>)> {
        let Some(issuer) = &self.s.workload_tokens else {
            tracing::warn!(
                target: "ruum::runtime_api",
                "a runtime route was refused: the core has no workload token key"
            );
            return None;
        };
        match issuer.verify(token, delegated) {
            Ok(c) => Some(admitted(&c)),
            Err(e) => {
                tracing::info!(target: "ruum::runtime_api", reason = %e, "a runtime route refused a token");
                None
            }
        }
    }

    /// `POST /peer` (card RT-GATE; `crate::runtime::peers`): whether the driver's record has
    /// the caller's own sandbox at `q.peer`. The sandbox must have the token's tenant, app,
    /// deployment (`dep`) and environment; an unknown, ambiguous or other sandbox's address is
    /// refused, and so is every peer when the core has no [`Services::runtime_peers`] (fail
    /// closed). A refusal is a security event in the log (`ruum::security`), with IDs, the
    /// reason and the peer address, never the token. An error of the book is an error (the
    /// runtime API answers `503`).
    pub async fn check_peer(&self, q: &PeerQuery) -> Result<PeerAnswer> {
        self.check_peer_bound(q, None).await
    }

    /// [`Self::check_peer`] for a token bound to the sandbox instance `bound` (a delegated
    /// token's `ins`): the sandbox at the address must also be that instance.
    pub async fn check_peer_bound(&self, q: &PeerQuery, bound: Option<Uuid>) -> Result<PeerAnswer> {
        use crate::runtime::{Environment, PeerLookup};
        let c = &q.caller;
        let refuse = |reason: &str| {
            tracing::warn!(
                target: "ruum::security",
                event = "runtime_peer_refused",
                reason,
                tenant = %c.tenant_id,
                app = %c.app_id,
                deployment = %c.deployment_id,
                environment = c.environment.as_str(),
                peer = %q.peer,
                "a runtime API request came from an address that is not its sandbox"
            );
            Ok(PeerAnswer::Refused)
        };
        let Some(book) = &self.s.runtime_peers else {
            return refuse("no_peer_book");
        };
        let found = book.peer(q.peer).await.map_err(|e| {
            crate::Error::Internal(format!("the runtime driver's peer record: {}", e.code()))
        })?;
        let p = match found {
            PeerLookup::Sandbox(p) => p,
            PeerLookup::Unknown => return refuse("unknown_peer"),
            PeerLookup::Ambiguous => return refuse("ambiguous_peer"),
        };
        let env = match c.environment {
            AppEnv::Live => Environment::Live,
            AppEnv::Preview => Environment::Preview,
        };
        let id = p.identity;
        if id.tenant != c.tenant_id
            || id.app != c.app_id
            || id.deployment != c.deployment_id
            || id.environment != env
        {
            return refuse("another_sandbox");
        }
        if bound.is_some_and(|b| b != p.instance.0) {
            return refuse("another_instance");
        }
        Ok(PeerAnswer::Admitted)
    }

    /// The tenant of the one sandbox at `q.peer` (see [`wire::PeerTenantQuery`]). A record that
    /// cannot answer is an error.
    pub async fn peer_tenant(&self, q: &PeerTenantQuery) -> Result<PeerTenantAnswer> {
        use crate::runtime::PeerLookup;
        let Some(book) = &self.s.runtime_peers else {
            return Ok(PeerTenantAnswer { tenant: None });
        };
        let found = book.peer(q.peer).await.map_err(|e| {
            crate::Error::Internal(format!("the runtime driver's peer record: {}", e.code()))
        })?;
        Ok(PeerTenantAnswer {
            tenant: match found {
                PeerLookup::Sandbox(p) => Some(p.identity.tenant),
                PeerLookup::Unknown | PeerLookup::Ambiguous => None,
            },
        })
    }

    /// The app row and the deployment of a principal that still serves (see the module docs).
    pub async fn serving(&self, c: &Caller) -> Result<Option<(AppRow, DeploymentRow)>> {
        Ok(self.serving_or_why(c).await?.ok())
    }

    /// [`Self::serving`], or why the platform does not let it run.
    pub async fn serving_or_why(
        &self,
        c: &Caller,
    ) -> Result<std::result::Result<(AppRow, DeploymentRow), NotServing>> {
        self.serving_as(c, false).await
    }

    /// [`Self::serving_or_why`]; with `any_release` a live caller serves with its live deployment of
    /// now, whichever one its token names.
    async fn serving_as(
        &self,
        c: &Caller,
        any_release: bool,
    ) -> Result<std::result::Result<(AppRow, DeploymentRow), NotServing>> {
        let gone = Ok(Err(NotServing::Stopped));
        let store = self.apps().store();
        let Some(app) = store.get_app(c.tenant_id, c.app_id).await? else {
            return gone;
        };
        let dep_id = match c.environment {
            // A live token serves only while its deployment is the live one.
            AppEnv::Live if c.principal == c.app_id.0 => match app.live_deployment_id {
                Some(d) if any_release || d == c.deployment_id => d,
                _ => return gone,
            },
            AppEnv::Live => return gone,
            AppEnv::Preview if c.deployment_id == c.principal => c.principal,
            AppEnv::Preview => return gone,
        };
        let Some(dep) = store.get_deployment(c.tenant_id, c.app_id, dep_id).await? else {
            return gone;
        };
        if dep.tenant_id != c.tenant_id
            || dep.app_node_id != c.app_id
            || dep.environment != record_env(c.environment)
        {
            return gone;
        }
        // The trash at once: the provider hook that suspends the app runs later.
        Ok(self
            .s
            .run_gate()
            .serves(&app, &dep)
            .await?
            .map(|()| (app, dep)))
    }

    /// The active rows of the principal ([`bound_rows`]).
    pub async fn active_rows(&self, c: &Caller) -> Result<Vec<BindingRow>> {
        bound_rows(&**self.apps().store(), c).await
    }

    /// `getAppSelf` (`POST /principal`).
    pub async fn principal(&self, c: &Caller) -> Result<PrincipalAnswer> {
        self.fresh(c.tenant_id).await?;
        let Some((_, dep)) = self.serving(c).await? else {
            return Ok(PrincipalAnswer::Gone);
        };
        let tenant_slug = self
            .apps()
            .store()
            .tenant_settings(c.tenant_id)
            .await?
            .map(|t| t.slug)
            .unwrap_or_default();
        let mut bindings: Vec<SelfBinding> = self
            .active_rows(c)
            .await?
            .iter()
            .map(|b| SelfBinding {
                name: b.name.clone(),
                kind: b.kind.as_str().to_string(),
                target_node_id: b.target_node_id,
                // The manifest's names (`view`, `edit`), not the graph's relations.
                role: b.role.map(|r| r.permission().to_string()),
                address: if b.kind == BindingKind::Api {
                    b.api
                        .as_deref()
                        .map(|api| super::bindings::api_binding_address(&b.name, api))
                } else {
                    None
                },
            })
            .collect();
        bindings.sort_by(|a, b| a.name.cmp(&b.name));
        let roles = dep
            .manifest
            .as_ref()
            .map(super::roles::manifest_roles)
            .unwrap_or_default()
            .into_iter()
            .map(|r| r.name)
            .collect();
        Ok(PrincipalAnswer::Serving {
            app: AppSelf {
                app_id: c.app_id,
                deployment_id: dep.id,
                environment: c.environment,
                tenant_slug,
                bindings,
                roles,
            },
        })
    }

    /// The context that may list the people of the tenant (backlog P-69): the person who made
    /// the caller's deployment (`created_by`: who deployed it, live or preview; the user of an
    /// agent that deployed it). `None` when that is not a person.
    fn lister_ctx(c: &Caller, dep: &DeploymentRow) -> Option<Context> {
        dep.created_by.effective_user().map(|u| Context {
            tenant: c.tenant_id,
            actor: Actor::user(u),
            scope: None,
            idempotency_key: None,
        })
    }

    /// `listAppSelfUsers` (`POST /holders`).
    pub async fn holders(&self, q: &HoldersQuery) -> Result<HoldersAnswer> {
        let c = &q.caller;
        self.fresh(c.tenant_id).await?;
        let Some((_, dep)) = self.serving(c).await? else {
            return Ok(HoldersAnswer::Gone);
        };
        let own = dep
            .manifest
            .as_ref()
            .map(super::roles::manifest_roles)
            .unwrap_or_default();
        if !own.iter().any(|r| r.name == q.role) {
            return Ok(HoldersAnswer::NoRole);
        }
        // A preview sees the roles of its own manifest; the grants follow the live manifest, so
        // a role only the preview declares has no holder yet.
        let live = self.apps().live_roles(c.tenant_id, c.app_id).await?;
        if !live.iter().any(|r| r.name == q.role) {
            return Ok(HoldersAnswer::Page {
                items: Vec::new(),
                next_cursor: None,
            });
        }
        let Some(ctx) = Self::lister_ctx(c, &dep) else {
            return Ok(HoldersAnswer::Page {
                items: Vec::new(),
                next_cursor: None,
            });
        };
        let page = match self
            .apps()
            .role_holders(
                &ctx,
                c.app_id,
                &q.role,
                PageRequest {
                    cursor: q.cursor.clone().map(Cursor),
                    limit: Some(q.limit.clamp(1, MAX_PAGE)),
                },
            )
            .await
        {
            Ok(p) => p,
            Err(Error::Api(a)) if a.code == ErrorCode::BadRequest => {
                return Ok(HoldersAnswer::BadCursor);
            }
            Err(Error::Api(a)) if a.code == ErrorCode::NotFound => {
                return Ok(HoldersAnswer::NoRole);
            }
            // The lister may no longer list the people (a guest, or gone): only the grants.
            Err(Error::Api(a)) if a.code == ErrorCode::PermissionDenied => {
                return Ok(HoldersAnswer::Page {
                    items: Vec::new(),
                    next_cursor: None,
                });
            }
            Err(e) => return Err(e),
        };
        let key = self.s.tenant_keys.tenant_key(c.tenant_id).await?;
        let items = page
            .items
            .into_iter()
            .map(|h| match h {
                super::roles::Holder::User(u) => Holder {
                    sub: pairwise(key.as_bytes(), c.app_id, u.0),
                    everyone: false,
                },
                super::roles::Holder::Everyone => Holder {
                    sub: "everyone:tenant".into(),
                    everyone: true,
                },
            })
            .collect();
        Ok(HoldersAnswer::Page {
            items,
            next_cursor: page.next_cursor.map(|c| c.0),
        })
    }

    /// The person of the tenant whose pairwise subject for `app` is `sub` (see the module docs).
    async fn find_person(
        &self,
        c: &Caller,
        lister: &Context,
        key: &[u8; 32],
        sub: &str,
    ) -> Result<Option<UserId>> {
        let now = Instant::now();
        if let Some(u) = self.subjects.lock().unwrap_or_else(|e| e.into_inner()).get(
            c.tenant_id,
            c.app_id,
            sub,
            now,
        ) {
            return Ok(Some(UserId(u)));
        }
        let mut cursor = None;
        let mut scanned = 0usize;
        loop {
            let page = match self
                .s
                .tenants
                .list_members(
                    lister,
                    PageRequest {
                        cursor,
                        limit: Some(PEOPLE_PER_PAGE),
                    },
                )
                .await
            {
                Ok(p) => p,
                Err(Error::Api(_)) => return Ok(None),
                Err(e) => return Err(e),
            };
            for m in &page.items {
                if pairwise(key, c.app_id, m.user_id.0) == sub {
                    self.subjects.lock().unwrap_or_else(|e| e.into_inner()).put(
                        c.tenant_id,
                        c.app_id,
                        sub,
                        m.user_id.0,
                        now,
                    );
                    return Ok(Some(m.user_id));
                }
            }
            scanned += page.items.len();
            match page.next_cursor {
                Some(next) if scanned < MAX_PEOPLE_SCANNED && !page.items.is_empty() => {
                    cursor = Some(next)
                }
                _ => return Ok(None),
            }
        }
    }

    /// The agent of `user` whose pairwise subject for `app` is `sub`.
    async fn find_agent(
        &self,
        c: &Caller,
        user: UserId,
        key: &[u8; 32],
        sub: &str,
    ) -> Result<Option<AgentId>> {
        let ctx = Context {
            tenant: c.tenant_id,
            actor: Actor::user(user),
            scope: None,
            idempotency_key: None,
        };
        let page = match self
            .s
            .agents
            .list(
                &ctx,
                Some(user),
                PageRequest {
                    cursor: None,
                    limit: Some(MAX_AGENTS_SCANNED),
                },
            )
            .await
        {
            Ok(p) => p,
            Err(Error::Api(_)) => return Ok(None),
            Err(e) => return Err(e),
        };
        Ok(page
            .items
            .iter()
            .find(|a| a.owner_id == user && pairwise(key, c.app_id, a.id.0) == sub)
            .map(|a| a.id))
    }

    /// `exchangeAppUserToken` (`POST /exchange`): see the module docs.
    pub async fn exchange(&self, q: &ExchangeQuery) -> Result<ExchangeAnswer> {
        use crate::apps::runtime_tokens::{MAX_DELEGATION_HOPS, valid_chain_entry};
        let c = &q.caller;
        self.fresh(c.tenant_id).await?;
        let Some((_, dep)) = self.serving(c).await? else {
            return Ok(ExchangeAnswer::Gone);
        };
        // The instance the delegated token is bound to (card RT-GATE): with the runtime
        // driver's record, the sandbox at the request's address must be the caller's, else no
        // token (and the user token's one exchange is not used up).
        let instance = match &self.s.runtime_peers {
            None => None,
            Some(book) => {
                let found = match q.peer {
                    Some(peer) => book.peer(peer).await.map_err(|e| {
                        crate::Error::Internal(format!(
                            "the runtime driver's peer record: {}",
                            e.code()
                        ))
                    })?,
                    None => crate::runtime::PeerLookup::Unknown,
                };
                match found {
                    crate::runtime::PeerLookup::Sandbox(p)
                        if p.identity.tenant == c.tenant_id
                            && p.identity.app == c.app_id
                            && p.identity.deployment == c.deployment_id
                            && matches!(
                                (p.identity.environment, c.environment),
                                (crate::runtime::Environment::Live, AppEnv::Live)
                                    | (crate::runtime::Environment::Preview, AppEnv::Preview)
                            ) =>
                    {
                        Some(p.instance.0)
                    }
                    _ => {
                        // The same fields as the `peer` route's event (card G-3d, backlog
                        // T-273 item 3): IDs and the address, never the token.
                        tracing::warn!(
                            target: "ruum::security",
                            event = "runtime_peer_refused",
                            reason = "exchange_from_another_sandbox",
                            tenant = %c.tenant_id,
                            app = %c.app_id,
                            deployment = %c.deployment_id,
                            environment = c.environment.as_str(),
                            peer = %PeerField(q.peer),
                            "an exchange came from an address that is not the caller's sandbox"
                        );
                        return Ok(ExchangeAnswer::Gone);
                    }
                }
            }
        };
        if !self.first_exchange(c, &q.jti).await? {
            return Ok(ExchangeAnswer::Replayed);
        }
        // Validate any incoming delegation chain (at most MAX_DELEGATION_HOPS entries).
        if q.chain.len() > MAX_DELEGATION_HOPS || !q.chain.iter().all(|e| valid_chain_entry(e)) {
            return Ok(ExchangeAnswer::NoBinding);
        }
        let is_app_actor = q.actor == "app";
        if !matches!(q.actor.as_str(), "user" | "agent" | "app") {
            return Ok(ExchangeAnswer::NoBinding);
        }
        // An `actor: app` token can only be exchanged for a `delegate: true` API binding and
        // only when another hop will not exceed `MAX_DELEGATION_HOPS` (design 9.10; decision
        // 0006-10; review R3).
        let can_add_hop = q.chain.len() < MAX_DELEGATION_HOPS;
        if is_app_actor && !can_add_hop {
            return Ok(ExchangeAnswer::NoBinding);
        }
        let mut bindings: Vec<String> = self
            .active_rows(c)
            .await?
            .into_iter()
            .filter(|r| {
                if !r.on_behalf_of_user {
                    return false;
                }
                match r.kind {
                    BindingKind::Node => !is_app_actor,
                    BindingKind::Api => can_add_hop && !r.scopes.is_empty(),
                    BindingKind::DatabaseBranch => false,
                }
            })
            .map(|r| r.name)
            .collect();
        bindings.sort();
        bindings.dedup();
        if bindings.is_empty() {
            return Ok(ExchangeAnswer::NoBinding);
        }
        let Some(lister) = Self::lister_ctx(c, &dep) else {
            return Ok(ExchangeAnswer::UnknownUser);
        };
        let key = self.s.tenant_keys.tenant_key(c.tenant_id).await?;
        let key = key.as_bytes();
        let (user_sub, agent_sub) = if q.actor == "agent" {
            match &q.on_behalf_of {
                Some(u) => (u.as_str(), Some(q.sub.as_str())),
                None => return Ok(ExchangeAnswer::UnknownUser),
            }
        } else if is_app_actor {
            // Delegated app-to-app call: `on_behalf_of` carries the user's pairwise subject for
            // this app (an app-actor call without `on_behalf_of` cannot be exchanged).
            match &q.on_behalf_of {
                Some(u) => (u.as_str(), None),
                None => return Ok(ExchangeAnswer::NoBinding),
            }
        } else {
            (q.sub.as_str(), None)
        };
        let Some(user) = self.find_person(c, &lister, key, user_sub).await? else {
            return Ok(ExchangeAnswer::UnknownUser);
        };
        let agent = match agent_sub {
            None => None,
            Some(s) => match self.find_agent(c, user, key, s).await? {
                Some(a) => Some(seal(&sealing_key(key, c.app_id, "agent"), a.0)),
                None => return Ok(ExchangeAnswer::UnknownUser),
            },
        };
        let user = seal(&sealing_key(key, c.app_id, "user"), user.0);
        let Some(issuer) = &self.s.workload_tokens else {
            return Err(Error::Internal("no workload token key".into()));
        };
        let chain = if is_app_actor {
            q.chain.clone()
        } else {
            Vec::new()
        };
        let access_token = issuer
            .sign_delegated_bound(
                &workload_of(c),
                bindings.clone(),
                user,
                agent,
                chain,
                instance,
            )?
            .expose()
            .to_string();
        Ok(ExchangeAnswer::Granted {
            bindings,
            user,
            agent,
            access_token,
        })
    }

    /// Claims the one exchange of the user token `jti` for the caller's app, in the shared
    /// idempotency store (Postgres on a server), so a second runtime API process, or one that
    /// restarted and lost its replay set, cannot exchange the same token again (Kimi review of
    /// run 14, R-3 finding 2). The insert is atomic: of two concurrent claims, one wins. The
    /// claim stays for the store's 24 hours, far longer than a user token lives (60 s), and it
    /// stores no response (the delegated token is a secret). A `jti` that is empty, long or not
    /// printable claims nothing (`false`).
    async fn first_exchange(&self, c: &Caller, jti: &str) -> Result<bool> {
        use crate::identity::idempotency::{Begin, KeyRef, request_hash};
        if jti.is_empty() || jti.len() > MAX_JTI_BYTES || !jti.bytes().all(|b| b.is_ascii_graphic())
        {
            return Ok(false);
        }
        let key = KeyRef {
            tenant: c.tenant_id,
            actor: c.app_id.0,
            key: format!("runtime-exchange:{jti}"),
        };
        let path = format!("{}/exchange", wire::PREFIX);
        let hash = request_hash("POST", &path, None, jti.as_bytes());
        match self.s.idempotency.begin(&key, "POST", &path, hash).await {
            Ok(Begin::Fresh) => Ok(true),
            // Exchanged before, or the first exchange still runs.
            Ok(Begin::Replay(_)) | Err(Error::Api(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// The context of the user of a delegation (an agent's context with its scope).
    async fn delegated_ctx(&self, c: &Caller, d: &Delegation) -> Result<Option<Context>> {
        let key = self.s.tenant_keys.tenant_key(c.tenant_id).await?;
        let user = UserId(open(&sealing_key(key.as_bytes(), c.app_id, "user"), d.user));
        let Some(agent) = d.agent else {
            return Ok(Some(Context {
                tenant: c.tenant_id,
                actor: Actor::user(user),
                scope: None,
                idempotency_key: None,
            }));
        };
        let agent = AgentId(open(&sealing_key(key.as_bytes(), c.app_id, "agent"), agent));
        let a = match self.s.agents.authenticate(c.tenant_id, agent).await {
            Ok(a) if a.owner_id == user => a,
            Ok(_) | Err(Error::Api(_)) => return Ok(None),
            Err(e) => return Err(e),
        };
        Ok(Some(Context {
            tenant: c.tenant_id,
            actor: Actor {
                actor: PrincipalRef {
                    kind: PrincipalKind::Agent,
                    id: PrincipalId(a.id.0),
                },
                on_behalf_of: Some(user),
            },
            scope: Some(a.scope.as_scope()),
            idempotency_key: None,
        }))
    }

    /// The checks of a read (see the module docs, "Bound content").
    pub async fn bound(&self, q: &ReadQuery) -> Result<std::result::Result<BoundNode, Refusal>> {
        let c = &q.caller;
        self.fresh(c.tenant_id).await?;
        if self.serving(c).await?.is_none() {
            return Ok(Err(Refusal::Gone));
        }
        let mut rows: Vec<BindingRow> = self
            .active_rows(c)
            .await?
            .into_iter()
            .filter(|r| r.kind == BindingKind::Node)
            .collect();
        if let Some(d) = &q.delegation {
            rows.retain(|r| r.on_behalf_of_user && d.bindings.contains(&r.name));
        }
        let app_ctx = principal_ctx(c);
        // 1. The node exists in this tenant (another tenant's node: the same answer).
        let above = match self.s.nodes.ancestors(&app_ctx, q.node_id).await {
            Ok(a) => a,
            Err(e) if is_not_found(&e) => return Ok(Err(Refusal::NotFound)),
            Err(Error::Api(_)) => return Ok(Err(Refusal::NotFound)),
            Err(e) => return Err(e),
        };
        // 2. A binding's target is the node or one of its ancestors.
        if !rows
            .iter()
            .any(|r| r.target_node_id == q.node_id || above.contains(&r.target_node_id))
        {
            return Ok(Err(Refusal::Denied));
        }
        // 3. The tuple: the app principal may view the node.
        if !self
            .s
            .authz
            .check(
                &app_subject(c.principal),
                "view",
                &ObjectRef::node(q.node_id),
                None,
            )
            .await?
        {
            return Ok(Err(Refusal::Denied));
        }
        // 4. Not in the trash (the store answers a trashed node only to `manage`).
        let node = match self.s.nodes.get(&app_ctx, q.node_id).await {
            Ok(n) if n.trashed_at.is_none() => n,
            Ok(_) => return Ok(Err(Refusal::NotFound)),
            Err(e) if is_not_found(&e) => return Ok(Err(Refusal::NotFound)),
            Err(Error::Api(_)) => return Ok(Err(Refusal::Denied)),
            Err(e) => return Err(e),
        };
        // 5. The user's right too.
        if let Some(d) = q.delegation.as_ref() {
            let Some(ctx) = self.delegated_ctx(c, d).await? else {
                return Ok(Err(Refusal::NotFound));
            };
            match authz::require(&*self.s.authz, &*self.s.nodes, &ctx, q.node_id, Role::View).await
            {
                Ok(()) => {}
                Err(e) if is_not_found(&e) => return Ok(Err(Refusal::NotFound)),
                Err(Error::Api(_)) => return Ok(Err(Refusal::Denied)),
                Err(e) => return Err(e),
            }
        }
        Ok(Ok(BoundNode { node, app_ctx }))
    }

    /// `readBoundContent` (`POST /content`): the head version of a bound file.
    pub async fn content(&self, q: &ReadQuery) -> Result<std::result::Result<Content, Refusal>> {
        let b = match self.bound(q).await? {
            Ok(b) => b,
            Err(r) => return Ok(Err(r)),
        };
        if b.node.kind != NodeKind::File || b.node.head_version.is_none() {
            return Ok(Err(Refusal::NotFound));
        }
        match self
            .s
            .transfers
            .open_content(&b.app_ctx, q.node_id, None, None)
            .await
        {
            Ok(c) => Ok(Ok(c)),
            Err(e) if is_not_found(&e) => Ok(Err(Refusal::NotFound)),
            Err(Error::Api(_)) => Ok(Err(Refusal::Denied)),
            Err(e) => Err(e),
        }
    }

    /// `listBoundChildren` (`POST /children`): one page of a bound folder.
    pub async fn children(&self, q: &ReadQuery) -> Result<std::result::Result<ChildPage, Refusal>> {
        let b = match self.bound(q).await? {
            Ok(b) => b,
            Err(r) => return Ok(Err(r)),
        };
        if b.node.kind != NodeKind::Folder {
            return Ok(Err(Refusal::NotFound));
        }
        let page = match self
            .s
            .nodes
            .list_children(
                &b.app_ctx,
                q.node_id,
                ChildOrder::Name,
                PageRequest {
                    cursor: q.cursor.clone().map(Cursor),
                    limit: Some(q.limit.unwrap_or(MAX_PAGE).clamp(1, MAX_PAGE)),
                },
            )
            .await
        {
            Ok(p) => p,
            Err(Error::Api(a)) if a.code == ErrorCode::BadRequest => {
                return Ok(Err(Refusal::BadCursor));
            }
            Err(e) if is_not_found(&e) => return Ok(Err(Refusal::NotFound)),
            Err(Error::Api(_)) => return Ok(Err(Refusal::Denied)),
            Err(e) => return Err(e),
        };
        let mut nodes: Vec<Node> = page
            .items
            .into_iter()
            .filter(|n| n.kind != NodeKind::Link && n.trashed_at.is_none())
            .collect();
        if let Some(d) = &q.delegation {
            let Some(ctx) = self.delegated_ctx(&q.caller, d).await? else {
                return Ok(Err(Refusal::NotFound));
            };
            // One bulk check for the page (at most MAX_PAGE children). The folder passed the
            // scope of an agent above, so its children are inside the scope's subtree too.
            let objects: Vec<ObjectRef> = nodes.iter().map(|n| ObjectRef::node(n.id)).collect();
            let seen =
                authz::own_view_bulk(&*self.s.authz, &authz::subject_of(&ctx), &objects).await?;
            let mut keep = seen.into_iter();
            nodes.retain(|_| keep.next().unwrap_or(false));
        }
        let items = nodes
            .into_iter()
            .map(|n| Child {
                node_id: n.id,
                kind: match n.kind {
                    NodeKind::File => "file",
                    NodeKind::Folder => "folder",
                    NodeKind::Typed => "typed",
                    NodeKind::Link => "link",
                }
                .to_string(),
                size: (n.kind == NodeKind::File).then_some(n.size_bytes),
                version_id: n.head_version.map(|v| v.0),
                updated_at: n
                    .updated_at
                    .format(&time::format_description::well_known::Rfc3339)
                    .unwrap_or_default(),
                name: n.name,
            })
            .collect();
        Ok(Ok(ChildPage {
            items,
            next_cursor: page.next_cursor.map(|c| c.0),
        }))
    }

    /// `publishAppEvent` (`POST /event`, card R-6b3): publishes an event of the live app of the
    /// token.
    ///
    /// The publisher is the app of the verified token, and only while its deployment is the live one;
    /// the topic and its scope come from the manifest of that deployment. A preview publishes nothing.
    /// With a delegated token the event names the person: it says who caused the event and gives the
    /// receiver no right. A person who is not in the space any more is refused (`Gone`). A delegation
    /// that carries an agent is refused, as in a call of another app: an event has no place for the agent
    /// or its scope, so it would name only the person. The content and the key are in no error and no
    /// log line.
    pub async fn publish_event(&self, q: &EventQuery) -> Result<EventAnswer> {
        let apps = self.apps();
        if !apps.events_enabled() {
            return Ok(EventAnswer::Off);
        }
        let c = &q.caller;
        self.fresh(c.tenant_id).await?;
        let Some((_, dep)) = self.serving(c).await? else {
            return Ok(EventAnswer::Gone);
        };
        if c.environment != AppEnv::Live {
            return Ok(EventAnswer::Undeclared);
        }
        if q.delegation.as_ref().is_some_and(|d| d.agent.is_some()) {
            return Ok(EventAnswer::AgentDelegation);
        }
        let manifest = dep.manifest.as_ref();
        let Some(scope) = manifest.and_then(|m| topic_scope(m, &q.topic)) else {
            return Ok(EventAnswer::Undeclared);
        };
        let (content, key) = (q.content.as_bytes(), q.idempotency_key.as_deref());
        if content.len() > events::MAX_CONTENT || events::check_event(content, key).is_err() {
            return Ok(EventAnswer::Invalid);
        }
        let person = match &q.delegation {
            None => None,
            Some(d) => {
                let Some(ctx) = self.delegated_ctx(c, d).await? else {
                    return Ok(EventAnswer::Gone);
                };
                let actor = ctx.actor;
                let person = actor.on_behalf_of.unwrap_or(UserId(actor.actor.id.0));
                if self.s.tenants.role_of(c.tenant_id, person).await?.is_none() {
                    return Ok(EventAnswer::Gone);
                }
                Some(person)
            }
        };
        let limits = EventLimits::of(self.s.tenants.find(c.tenant_id).await?.plan);
        let event = PlainEvent {
            tenant: c.tenant_id,
            app: c.app_id,
            topic: &q.topic,
            scope,
            content,
            idempotency_key: key,
            on_behalf_of: person,
            trace: q.trace.as_deref().filter(|t| events::is_trace(t)),
        };
        let store = apps.deps().events.clone();
        let publisher = AppEvents::new(store, self.s.tenant_keys.clone());
        let answer = publisher.publish(event, &limits).await?;
        if let Published::Accepted {
            event,
            subscribers,
            repeated: false,
        } = answer
        {
            events::delivery::record_accepted(&self.s, c, &q.topic, event, subscribers);
        }
        Ok(match answer {
            Published::Accepted {
                event, subscribers, ..
            } => EventAnswer::Accepted {
                event_id: event,
                subscribers,
            },
            Published::NoApp => EventAnswer::Gone,
            Published::KeyReused => EventAnswer::KeyReused,
            Published::TooManySubscribers => EventAnswer::TooManySubscribers,
            Published::RateLimited(wait) => EventAnswer::RateLimited {
                retry_after: wait.as_secs_f64().ceil() as u64,
            },
            Published::StorageFull => EventAnswer::StorageFull {
                retry_after: FULL_RETRY_AFTER,
            },
            Published::MakingRoom => EventAnswer::MakingRoom {
                retry_after: ROOM_RETRY_AFTER,
            },
        })
    }

    /// The active binding `name` of the live app `c` to the events API `api` of `target` that has `scope`,
    /// as its row and the relationship store say now (card R-6c): not the subscription, which follows the
    /// binding and can be late. Of two (a release writes the new row before the old one ends) the one that
    /// was made first, and whether the relationship store agrees. `None`: there is no such binding.
    pub(crate) async fn events_binding(
        &self,
        c: &Caller,
        name: &str,
        (target, api, scope): (NodeId, &str, &str),
    ) -> Result<Option<(BindingRow, bool)>> {
        self.fresh(c.tenant_id).await?;
        let holds = |r: &BindingRow| {
            r.kind == BindingKind::Api
                && r.name == name
                && r.target_node_id == target
                && r.api.as_deref() == Some(api)
                && r.scopes.iter().any(|s| s == scope)
        };
        let rows = self.active_rows(c).await?.into_iter().filter(holds);
        let Some(row) = rows.min_by_key(|r| r.created_at) else {
            return Ok(None);
        };
        let object = super::bindings::api_scope_object(target, api, scope);
        let subject = app_subject(c.principal);
        let allowed = self.s.authz.check(&subject, "call", &object, None).await?;
        Ok(Some((row, allowed)))
    }

    /// The active binding `name` of the live app `c` to the file or folder `target`, as
    /// [`Self::events_binding`] finds it, and whether the relationship store gives the app `view` on it (card
    /// R-6e). It says nothing of a node below the target.
    pub(crate) async fn node_events_binding(
        &self,
        c: &Caller,
        name: &str,
        target: NodeId,
    ) -> Result<Option<(BindingRow, bool)>> {
        self.fresh(c.tenant_id).await?;
        let holds = |r: &BindingRow| {
            r.kind == BindingKind::Node && r.name == name && r.target_node_id == target
        };
        let rows = self.active_rows(c).await?.into_iter().filter(holds);
        let Some(row) = rows.min_by_key(|r| r.created_at) else {
            return Ok(None);
        };
        let (subject, object) = (app_subject(c.principal), ObjectRef::node(target));
        let allowed = self.s.authz.check(&subject, "view", &object, None).await?;
        Ok(Some((row, allowed)))
    }

    /// `POST /topic`: whether the live manifest declares the topic, for a runtime API whose switch
    /// of events is off ([`topic_declared`]). A preview publishes nothing.
    pub async fn topic(&self, q: &TopicQuery) -> Result<TopicAnswer> {
        let c = &q.caller;
        self.fresh(c.tenant_id).await?;
        let Some((_, dep)) = self.serving(c).await? else {
            return Ok(TopicAnswer::Gone);
        };
        if c.environment != AppEnv::Live {
            return Ok(TopicAnswer::Undeclared);
        }
        Ok(
            if dep
                .manifest
                .as_ref()
                .is_some_and(|m| topic_declared(m, &q.topic))
            {
                TopicAnswer::Declared
            } else {
                TopicAnswer::Undeclared
            },
        )
    }

    /// The live deployment and the parsed live manifest of `target` in `tenant`, a web app that may
    /// run now ([`super::run_gate`]), or why not.
    async fn serving_target(
        &self,
        tenant: TenantId,
        target: NodeId,
    ) -> Result<std::result::Result<(AppRow, DeploymentRow, Value), NotServing>> {
        let store = self.apps().store();
        let Some(app) = store.get_app(tenant, target).await? else {
            return Ok(Err(NotServing::Stopped));
        };
        let Some(live_id) = app.live_deployment_id else {
            return Ok(Err(NotServing::Stopped));
        };
        let Some(dep) = store.get_deployment(tenant, target, live_id).await? else {
            return Ok(Err(NotServing::Stopped));
        };
        if dep.tenant_id != tenant
            || dep.app_node_id != target
            || dep.environment != RecordEnv::Live
        {
            return Ok(Err(NotServing::Stopped));
        }
        if let Err(why) = self.s.run_gate().serves(&app, &dep).await? {
            return Ok(Err(why));
        }
        let Some(manifest) = dep.manifest.clone() else {
            return Ok(Err(NotServing::Stopped));
        };
        Ok(Ok((app, dep, manifest)))
    }

    /// Checks whether the delegated user (and agent, if any) may use `target`, and returns the
    /// user and the user's pairwise subject for `target`.
    async fn delegated_target_subject(
        &self,
        tenant: TenantId,
        caller_app: NodeId,
        target: NodeId,
        sealed_user: Uuid,
        sealed_agent: Option<Uuid>,
    ) -> Result<Option<(UserId, String)>> {
        let key = self.s.tenant_keys.tenant_key(tenant).await?;
        let user = UserId(open(
            &sealing_key(key.as_bytes(), caller_app, "user"),
            sealed_user,
        ));
        // Design 9.10: the effective right is the user's right intersected with A's binding and
        // B's API scopes. The user must hold `use` on the called app.
        if !self
            .s
            .authz
            .check(
                &SubjectRef::user(user),
                "use",
                &ObjectRef::node(target),
                None,
            )
            .await?
        {
            return Ok(None);
        }
        if let Some(sealed_agent) = sealed_agent {
            let agent_id = AgentId(open(
                &sealing_key(key.as_bytes(), caller_app, "agent"),
                sealed_agent,
            ));
            let a = match self.s.agents.authenticate(tenant, agent_id).await {
                Ok(a) if a.owner_id == user => a,
                Ok(_) | Err(Error::Api(_)) => return Ok(None),
                Err(e) => return Err(e),
            };
            let agent_ctx = Context {
                tenant,
                actor: Actor {
                    actor: PrincipalRef {
                        kind: PrincipalKind::Agent,
                        id: PrincipalId(a.id.0),
                    },
                    on_behalf_of: Some(user),
                },
                scope: Some(a.scope.as_scope()),
                idempotency_key: None,
            };
            if authz::require(
                &*self.s.authz,
                &*self.s.nodes,
                &agent_ctx,
                target,
                Role::View,
            )
            .await
            .is_err()
            {
                return Ok(None);
            }
        }
        Ok(Some((user, pairwise(key.as_bytes(), target, user.0))))
    }

    /// Common authorization for an app-to-app API binding (`call_api` and `issue_binding_token`).
    #[allow(clippy::too_many_arguments)]
    async fn authorize_api_binding(
        &self,
        c: &Caller,
        binding_name: &str,
        expected_api: Option<&str>,
        requested_scopes: Option<&[String]>,
        delegation: Option<&Delegation>,
        require_external: bool,
        counted: bool,
    ) -> Result<std::result::Result<AuthorizedApiBinding, ApiAuthFailure>> {
        use crate::apps::runtime_tokens::{MAX_DELEGATION_HOPS, valid_chain_entry};
        // The rate of the caller's checks first, before any store read or SpiceDB check (review
        // of B-3b, required change 2; `apps::call_rates`). A question of a held call with a
        // valid mark was counted at its first check (card LIMITS-3, T-312).
        if counted && let Some(retry_after) = self.s.app_calls.hit(c.tenant_id, c.principal) {
            return Ok(Err(ApiAuthFailure::RateLimited(retry_after)));
        }
        self.fresh(c.tenant_id).await?;
        match self.serving_or_why(c).await? {
            Ok(_) => {}
            Err(NotServing::OverLimit) => return Ok(Err(ApiAuthFailure::OverLimit)),
            Err(NotServing::Trashed | NotServing::Stopped) => {
                return Ok(Err(ApiAuthFailure::Gone));
            }
        }
        let rows = self.active_rows(c).await?;
        let Some(row) = rows.into_iter().find(|r| {
            r.kind == BindingKind::Api
                && r.name == binding_name
                && expected_api.is_none_or(|a| r.api.as_deref() == Some(a))
        }) else {
            return Ok(Err(ApiAuthFailure::Denied));
        };
        let Some(api_name) = row.api.clone() else {
            return Ok(Err(ApiAuthFailure::Denied));
        };
        if row.scopes.is_empty() {
            return Ok(Err(ApiAuthFailure::Denied));
        }
        let target = row.target_node_id;
        let (target_dep, manifest) = match self.serving_target(c.tenant_id, target).await? {
            Ok((_, dep, manifest)) => (dep, manifest),
            Err(NotServing::OverLimit) => return Ok(Err(ApiAuthFailure::OverLimit)),
            Err(NotServing::Trashed | NotServing::Stopped) => {
                return Ok(Err(ApiAuthFailure::Denied));
            }
        };
        let Some(manifest_api) = super::apis::find_manifest_api(&manifest, &api_name) else {
            return Ok(Err(ApiAuthFailure::Denied));
        };
        let api_ok = if require_external {
            manifest_api.allows_external_binding_tokens()
        } else {
            manifest_api.allows_app_bindings()
        };
        if !api_ok {
            return Ok(Err(ApiAuthFailure::Denied));
        }
        // Candidate scopes: intersection of the active binding row's scopes and the called app's
        // live manifest scopes; for a preview caller, its live `preview_scopes` (so narrowing them
        // takes effect at once for running previews; Kimi review of B-3b, finding 2).
        let live_scopes = caller_scope_cap(&manifest_api, c.environment);
        let granted: Vec<String> = row
            .scopes
            .iter()
            .filter(|s| live_scopes.contains(s.as_str()))
            .cloned()
            .collect();
        let candidates: Vec<String> = match requested_scopes {
            Some(req) => {
                if req.is_empty() || req.len() > 50 {
                    return Ok(Err(ApiAuthFailure::Denied));
                }
                let mut seen = std::collections::BTreeSet::new();
                let mut narrowed = Vec::with_capacity(req.len());
                for s in req {
                    if !super::apis::valid_scope_name(s) || !granted.contains(s) {
                        return Ok(Err(ApiAuthFailure::Denied));
                    }
                    if seen.insert(s.as_str()) {
                        narrowed.push(s.clone());
                    }
                }
                narrowed
            }
            None => granted,
        };
        if candidates.is_empty() {
            return Ok(Err(ApiAuthFailure::Denied));
        }
        // Every scope must also pass SpiceDB `app_api_scope:<target>/<api>/<scope|>#call@app:<principal>`.
        let mut effective = Vec::with_capacity(candidates.len());
        for s in &candidates {
            let allowed = self
                .s
                .authz
                .check(
                    &app_subject(c.principal),
                    "call",
                    &super::bindings::api_scope_object(target, &api_name, s),
                    None,
                )
                .await?;
            if allowed {
                effective.push(s.clone());
            } else if requested_scopes.is_some() {
                // Explicit subset request: if any requested scope is revoked in the graph, refuse.
                return Ok(Err(ApiAuthFailure::Denied));
            }
        }
        if effective.is_empty() {
            return Ok(Err(ApiAuthFailure::Denied));
        }
        // Delegation check (design 9.10, max 3 hops).
        let (user, on_behalf_of, chain, sealed_user, sealed_agent) = match delegation {
            None => (None, None, Vec::new(), None, None),
            Some(d) => {
                // A delegation that carries an agent is refused: the next app's `Ruum-User` has
                // no place for the agent, so its scope would not reach the later hops (review of
                // the B-3b draft). Agents use live apps only when S1 arrives.
                if !row.on_behalf_of_user
                    || d.agent.is_some()
                    || !d.bindings.iter().any(|b| b == &row.name)
                    || d.chain.len() >= MAX_DELEGATION_HOPS
                    || !d.chain.iter().all(|e| valid_chain_entry(e))
                {
                    return Ok(Err(ApiAuthFailure::Denied));
                }
                let Some((user, obo)) = self
                    .delegated_target_subject(c.tenant_id, c.app_id, target, d.user, d.agent)
                    .await?
                else {
                    return Ok(Err(ApiAuthFailure::Denied));
                };
                let mut next_chain = d.chain.clone();
                next_chain.push(format!("app:{}", c.app_id.0));
                (Some(user), Some(obo), next_chain, Some(d.user), d.agent)
            }
        };
        // The `tenant` claim of the called app's `Ruum-User`: never empty (review of B-3b).
        let Some(tenant_slug) = self
            .apps()
            .store()
            .tenant_settings(c.tenant_id)
            .await?
            .map(|t| t.slug)
            .filter(|s| !s.is_empty())
        else {
            return Err(Error::Internal("the tenant has no slug".into()));
        };
        Ok(Ok(AuthorizedApiBinding {
            binding_id: row.id,
            target_app_id: target,
            target_deployment_id: target_dep.id,
            target_sandbox: super::sandboxes::is_sandbox(target_dep.manifest.as_ref()),
            tenant_slug,
            api: api_name,
            scopes: effective,
            user,
            on_behalf_of,
            chain,
            sealed_user,
            sealed_agent,
        }))
    }

    /// `POST /internal/runtime/v1/call` (card B-3b + G-3): authorizes an internal gateway call,
    /// resolves the called app's sandbox upstream if configured, records the hop in the tenant's
    /// audit log (no record, no call; card G-3c), and gives the runtime API the call's ticket.
    /// The called app's telemetry row is written when the runtime API sends the ticket back with
    /// the call's final status ([`Self::call_done`]).
    /// The key of the held-call marks of the caller (card LIMITS-3,
    /// [`crate::apps::call_rates::held::mark_key`]): the same on every core replica. `None`
    /// when the tenant key cannot be read: the question counts, and the `starting` answer has
    /// no mark (the next question counts too, as before the card).
    async fn held_mark_key(&self, c: &Caller) -> Option<[u8; 32]> {
        use crate::apps::call_rates::held::mark_key;
        match self.s.tenant_keys.tenant_key(c.tenant_id).await {
            Ok(k) => Some(mark_key(k.as_bytes(), c.app_id)),
            Err(e) => {
                tracing::warn!(
                    target: "ruum::runtime_api",
                    tenant = %c.tenant_id,
                    error = %e,
                    "held-call mark: the tenant key could not be read; the question counts"
                );
                None
            }
        }
    }

    pub async fn call_api(&self, q: &ApiCallQuery) -> Result<ApiCallAnswer> {
        use crate::apps::runtime_tokens::CallTicketClaims;
        use crate::identity::app_sign_in::wire::{UpstreamAnswer, UpstreamQuery};
        use crate::runtime::Environment as RuntimeEnv;
        use crate::telemetry::SourceIdentity;
        // A question of a held call with a mark of the caller's key, for this call, that this
        // process did not take before, does not count against the rate again (card LIMITS-3,
        // T-312); any other question counts. The tenant key is read only for a mark.
        let bound = crate::apps::call_rates::held::Bound {
            caller: &q.caller,
            binding: &q.binding,
            api: &q.api,
        };
        let marks = self.s.app_calls.held();
        let mut mark_key = None;
        if q.held.is_some() {
            mark_key = self.held_mark_key(&q.caller).await;
        }
        let taken = match (&q.held, &mark_key) {
            (Some(mark), Some(key)) => marks.take(key, &bound, mark, crate::now()),
            _ => None,
        };
        let held = taken.is_some();
        let auth = match self
            .authorize_api_binding(
                &q.caller,
                &q.binding,
                Some(&q.api),
                None,
                q.delegation.as_ref(),
                false,
                !held,
            )
            .await?
        {
            Ok(a) => a,
            Err(ApiAuthFailure::Gone) => return Ok(ApiCallAnswer::Gone),
            // A space over its usage cap (card I-8): the called app neither starts nor answers.
            Err(ApiAuthFailure::OverLimit) => return Ok(ApiCallAnswer::OverLimit),
            Err(ApiAuthFailure::Denied) => return Ok(ApiCallAnswer::Denied),
            Err(ApiAuthFailure::RateLimited(retry_after)) => {
                return Ok(ApiCallAnswer::RateLimited { retry_after });
            }
        };
        let upstream_url = if auth.target_sandbox {
            match &self.s.sandboxes {
                Some(dir) => {
                    match dir
                        .upstream(&UpstreamQuery {
                            tenant_id: q.caller.tenant_id,
                            app_id: auth.target_app_id,
                            deployment_id: auth.target_deployment_id,
                            environment: AppEnv::Live,
                        })
                        .await?
                    {
                        UpstreamAnswer::Ready { url } => Some(url),
                        UpstreamAnswer::Starting => {
                            // The next question sends a mark (card LIMITS-3): the next of
                            // this call's chain, or the first one after a counted check.
                            if mark_key.is_none() {
                                mark_key = self.held_mark_key(&q.caller).await;
                            }
                            let held = mark_key.and_then(|key| match taken {
                                Some(t) => marks.next(&key, &bound, t),
                                None => Some(marks.first(&key, &bound, crate::now())),
                            });
                            return Ok(ApiCallAnswer::Starting { held });
                        }
                        UpstreamAnswer::OverLimit => return Ok(ApiCallAnswer::OverLimit),
                        UpstreamAnswer::NotRunning | UpstreamAnswer::Crashed => {
                            return Ok(ApiCallAnswer::NotRunning);
                        }
                    }
                }
                None => None,
            }
        } else {
            None
        };
        // The called app's `Ruum-User`, signed here: the runtime API holds no private key
        // (review of B-3b, required change 3; decision 0006-1). Without the key no call passes.
        let (Some(key), Some(issuer)) = (&self.s.app_user_tokens, &self.s.workload_tokens) else {
            tracing::error!(
                target: "ruum::runtime_api",
                "an internal gateway call was refused: the core has no user token key \
                 (RUUM_APP_USER_TOKEN_KEY_FILE)"
            );
            return Err(Error::Internal("no user token key".into()));
        };
        let user_token = sign_app_call_user_token(key, issuer.issuer(), &q.caller, &auth)?;
        let claims = CallTicketClaims::new(
            issuer.issuer(),
            &workload_of(&q.caller),
            auth.target_app_id,
            auth.target_deployment_id,
            auth.api.clone(),
            auth.scopes.clone(),
            auth.on_behalf_of.clone(),
            auth.chain.clone(),
        );
        // The hop in the tenant's audit log (design 9.10: "every hop is in the audit log"; card
        // G-3c): one record per hop, before the call, and the call does not pass when the
        // record fails.
        self.audit_hop(
            &q.caller,
            auth.user,
            auth.target_app_id,
            auth.target_deployment_id,
            &auth.api,
            &auth.scopes,
            &auth.chain,
            VIA_INTERNAL_GATEWAY,
            Some(claims.jti),
        )
        .await?;
        let ticket = if q.status_after {
            Some(SignedCallTicket(
                issuer.sign_call_ticket(&claims)?.expose().to_string(),
            ))
        } else {
            // A runtime API of an earlier release: the row before the call, without a status,
            // metered, and no record, no call (review of B-3b, required change 1). The row
            // names the call of the hop's audit record (card G-3d).
            let call = claims.jti;
            self.s
                .telemetry
                .record_app_api_call(
                    SourceIdentity {
                        tenant: q.caller.tenant_id,
                        app: auth.target_app_id,
                        deployment: auth.target_deployment_id,
                        environment: RuntimeEnv::Live,
                    },
                    q.caller.app_id,
                    q.caller.principal,
                    &auth.api,
                    &auth.scopes,
                    auth.on_behalf_of.is_some(),
                    &auth.chain,
                    VIA_INTERNAL_GATEWAY,
                    None,
                    Some(call),
                )
                .await?;
            None
        };
        Ok(ApiCallAnswer::Allowed {
            target_app_id: auth.target_app_id,
            target_deployment_id: auth.target_deployment_id,
            tenant_slug: auth.tenant_slug,
            api: auth.api,
            scopes: auth.scopes,
            on_behalf_of: auth.on_behalf_of,
            chain: auth.chain,
            upstream_url,
            sandbox: auth.target_sandbox,
            user_token: Some(SignedUserToken(user_token)),
            ticket,
        })
    }

    /// `POST /internal/runtime/v1/call-done` (card G-3c): writes the called app's telemetry row
    /// of an internal gateway call with the call's final status, after the called app answered
    /// or failed. One row per call: the values come from the ticket the core signed in
    /// [`Self::call_api`] (only the status from the runtime API), the ticket must be the
    /// caller's own and live, and each ticket writes once in this process. The row is metered
    /// as before (review of B-3b, required change 1): a refused meter or a failed write is an
    /// error.
    pub async fn call_done(&self, q: &ApiCallDone) -> Result<ApiCallDoneAnswer> {
        use crate::runtime::Environment as RuntimeEnv;
        use crate::telemetry::SourceIdentity;
        let Some(issuer) = &self.s.workload_tokens else {
            return Ok(ApiCallDoneAnswer::Refused);
        };
        let t = match issuer.verify_call_ticket(q.ticket.expose()) {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(target: "ruum::runtime_api", reason = %e, "a call ticket was refused");
                return Ok(ApiCallDoneAnswer::Refused);
            }
        };
        if !same_caller(&caller_of(&t.caller), &q.caller) || !(100..=599).contains(&q.status) {
            tracing::warn!(
                target: "ruum::runtime_api",
                "a call ticket was refused: another caller, or not an HTTP status"
            );
            return Ok(ApiCallDoneAnswer::Refused);
        }
        // Each ticket writes once, in every core process and after a restart: the claim is a row
        // of the shared idempotency store (review of G-3c finding 1).
        if !self.first_call_done(&q.caller, t.id).await? {
            tracing::warn!(target: "ruum::runtime_api", "a call ticket was used again");
            return Ok(ApiCallDoneAnswer::Refused);
        }
        let target_id = SourceIdentity {
            tenant: q.caller.tenant_id,
            app: t.target_app,
            deployment: t.target_deployment,
            environment: RuntimeEnv::Live,
        };
        // A failed write keeps the claim: the meter or the store may have taken the row before
        // the error, so a second write could count the call twice (Kimi re-check of G-3c,
        // finding 1). The runtime API then answers the caller `503` (fail closed).
        self.s
            .telemetry
            .record_app_api_call(
                target_id,
                q.caller.app_id,
                q.caller.principal,
                &t.api,
                &t.scopes,
                t.on_behalf_of.is_some(),
                &t.chain,
                VIA_INTERNAL_GATEWAY,
                Some(q.status),
                Some(t.id),
            )
            .await?;
        Ok(ApiCallDoneAnswer::Recorded)
    }

    /// Claims call ticket `id` of `caller` in the shared idempotency store (as
    /// [`Self::first_exchange`] claims an exchange): whether this is its first use. The claim
    /// is never given up. It stays for
    /// [`crate::apps::runtime_tokens::CALL_TICKET_CLAIM_SECONDS`], a little longer than a ticket
    /// lives (card G-3d, backlog T-267 item 1): one row per call, so 24 hours would keep up to
    /// about 1.7 million rows a day per calling principal at the allowed rate.
    async fn first_call_done(&self, c: &Caller, id: Uuid) -> Result<bool> {
        use crate::apps::runtime_tokens::CALL_TICKET_CLAIM_SECONDS;
        use crate::identity::idempotency::{Begin, KeyRef, request_hash};
        let key = KeyRef {
            tenant: c.tenant_id,
            actor: c.app_id.0,
            key: format!("runtime-call-done:{id}"),
        };
        let path = format!("{}/call-done", wire::PREFIX);
        let hash = request_hash("POST", &path, None, id.as_bytes());
        let keep = ::time::Duration::seconds(CALL_TICKET_CLAIM_SECONDS);
        match self
            .s
            .idempotency
            .begin_kept(&key, "POST", &path, hash, keep)
            .await
        {
            Ok(Begin::Fresh) => Ok(true),
            // Used before, or its first use still runs.
            Ok(Begin::Replay(_)) | Err(Error::Api(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Records one app-to-app hop in the tenant's audit log (design 9.10, card G-3c): the
    /// calling app principal is the actor (with the user it acts for, when delegated), the
    /// called app the target. `data` names the calling app, its deployment and environment,
    /// the called deployment, the API and scopes, the chain, the path (`via`) and the call ID.
    /// No request or answer body, no header and no token.
    #[allow(clippy::too_many_arguments)]
    async fn audit_hop(
        &self,
        caller: &Caller,
        user: Option<UserId>,
        target_app: NodeId,
        target_deployment: Uuid,
        api: &str,
        scopes: &[String],
        chain: &[String],
        via: &str,
        call: Option<Uuid>,
    ) -> Result<()> {
        let ctx = Context {
            tenant: caller.tenant_id,
            actor: Actor {
                actor: PrincipalRef {
                    kind: PrincipalKind::App,
                    id: PrincipalId(caller.principal),
                },
                on_behalf_of: user,
            },
            scope: None,
            idempotency_key: None,
        };
        let mut data = serde_json::json!({
            "caller_app": caller.app_id.to_string(),
            "caller_deployment": caller.deployment_id.to_string(),
            "caller_environment": caller.environment.as_str(),
            "target_deployment": target_deployment.to_string(),
            "api": api,
            "scopes": scopes,
            "chain": chain,
            "via": via,
        });
        if let Some(call) = call {
            data["call"] = serde_json::Value::String(call.to_string());
        }
        let entry = crate::audit::NewAuditEntry::new(crate::audit::events::actions::APP_API_CALL)
            .target("app", target_app)
            .data(data);
        self.s.audit.record(&ctx, entry).await
    }

    /// `POST /internal/runtime/v1/binding-token` (card B-3b): mints a short-lived (`60 s`)
    /// `app_binding` JWT for calling a bound external HTTP API through the app gateway.
    pub async fn issue_binding_token(&self, q: &BindingTokenQuery) -> Result<BindingTokenAnswer> {
        use crate::apps::runtime_tokens::{BINDING_TOKEN_SECONDS, BindingTokenClaims};
        let auth = match self
            .authorize_api_binding(
                &q.caller,
                &q.binding,
                None,
                q.scopes.as_deref(),
                q.delegation.as_ref(),
                true,
                true,
            )
            .await?
        {
            Ok(a) => a,
            // An app whose space is over its cap stops too: it gets no new token.
            Err(ApiAuthFailure::Gone | ApiAuthFailure::OverLimit) => {
                return Ok(BindingTokenAnswer::Gone);
            }
            Err(ApiAuthFailure::Denied) => return Ok(BindingTokenAnswer::Denied),
            Err(ApiAuthFailure::RateLimited(retry_after)) => {
                return Ok(BindingTokenAnswer::RateLimited { retry_after });
            }
        };
        let Some(issuer) = &self.s.workload_tokens else {
            return Err(Error::Internal("no workload token key".into()));
        };
        let claims = BindingTokenClaims::new(
            issuer.issuer(),
            &workload_of(&q.caller),
            auth.target_app_id,
            auth.binding_id,
            auth.api.clone(),
            auth.scopes.clone(),
            auth.sealed_user,
            auth.sealed_agent,
            auth.chain,
        );
        let token = issuer.sign_binding_token(&claims)?.expose().to_string();
        Ok(BindingTokenAnswer::Issued {
            access_token: token,
            expires_in: BINDING_TOKEN_SECONDS,
            api: auth.api,
            scopes: auth.scopes,
        })
    }

    /// `POST /internal/gateway/v1/app-binding` (card B-3b): verifies a short-lived `app_binding`
    /// JWT at the gateway edge against `(tenant, target_app)` — checking signature, expiry,
    /// tenant, target app, caller serving state, live binding revocation, target live API and
    /// scopes (including SpiceDB `app_api_scope#call`), and delegation — and logs the call as the
    /// calling app in the called app's telemetry.
    /// A `recheck` (an open WebSocket or long answer) neither counts against the caller's rate nor
    /// writes a telemetry row. It asks whether the right is still there, so a call that began in
    /// time goes on when only its token ended (it cannot be renewed) or the calling app has a new
    /// release that keeps the binding (card LR-3).
    pub async fn verify_gateway_binding_token(
        &self,
        tenant: TenantId,
        target_app: NodeId,
        token: &str,
        recheck: bool,
    ) -> Result<crate::identity::app_sign_in::wire::AppBindingAnswer> {
        use crate::apps::runtime_tokens::MAX_DELEGATION_HOPS;
        use crate::identity::app_sign_in::wire::{AppBindingAnswer, AppBindingInfo};
        use crate::runtime::Environment as RuntimeEnv;
        use crate::telemetry::SourceIdentity;
        let Some(issuer) = &self.s.workload_tokens else {
            return Ok(AppBindingAnswer::Unauthorized);
        };
        let verified = if recheck {
            issuer.verify_binding_token_of_open_call(token)
        } else {
            issuer.verify_binding_token(token)
        };
        let Ok(bt) = verified else {
            return Ok(AppBindingAnswer::Unauthorized);
        };
        // Tenant and target app isolation: cross-tenant or wrong-app tokens are refused 401.
        if bt.caller.tenant != tenant || bt.target_app != target_app {
            return Ok(AppBindingAnswer::Unauthorized);
        }
        // The rate of the caller's checks, before any store read (review of B-3b, required
        // change 2). The principal comes from the verified token.
        if !recheck && let Some(retry_after) = self.s.app_calls.hit(tenant, bt.caller.principal) {
            return Ok(AppBindingAnswer::RateLimited { retry_after });
        }
        self.fresh(tenant).await?;
        let caller = caller_of(&bt.caller);
        let mut serving = self.serving_as(&caller, recheck).await?;
        if recheck && serving.is_err() {
            // The app and its deployment are two reads: a release between them is no end.
            serving = self.serving_as(&caller, true).await?;
        }
        if serving.is_err() {
            return Ok(AppBindingAnswer::Unauthorized);
        }
        // Check that the binding row is still active (revocation check).
        let rows = self.active_rows(&caller).await?;
        let Some(row) = rows.into_iter().find(|r| {
            r.id == bt.binding_id
                && r.kind == BindingKind::Api
                && r.target_node_id == target_app
                && r.api.as_deref() == Some(bt.api.as_str())
        }) else {
            return Ok(AppBindingAnswer::Forbidden);
        };
        let Ok((_, target_dep, manifest)) = self.serving_target(tenant, target_app).await? else {
            return Ok(AppBindingAnswer::Forbidden);
        };
        let Some(manifest_api) = super::apis::find_manifest_api(&manifest, &bt.api) else {
            return Ok(AppBindingAnswer::Forbidden);
        };
        if !manifest_api.allows_external_binding_tokens() {
            return Ok(AppBindingAnswer::Forbidden);
        }
        let live_scopes = caller_scope_cap(&manifest_api, caller.environment);
        for scope in &bt.scopes {
            if !row.scopes.contains(scope) || !live_scopes.contains(scope.as_str()) {
                return Ok(AppBindingAnswer::Forbidden);
            }
            if !self
                .s
                .authz
                .check(
                    &app_subject(bt.caller.principal),
                    "call",
                    &super::bindings::api_scope_object(target_app, &bt.api, scope),
                    None,
                )
                .await?
            {
                return Ok(AppBindingAnswer::Forbidden);
            }
        }
        let on_behalf_of = match bt.user {
            None => None,
            Some(sealed_user) => {
                if !row.on_behalf_of_user
                    || bt.agent.is_some()
                    || bt.chain.len() > MAX_DELEGATION_HOPS
                {
                    return Ok(AppBindingAnswer::Forbidden);
                }
                match self
                    .delegated_target_subject(
                        tenant,
                        bt.caller.app,
                        target_app,
                        sealed_user,
                        bt.agent,
                    )
                    .await?
                {
                    Some(found) => Some(found),
                    None => return Ok(AppBindingAnswer::Forbidden),
                }
            }
        };
        let (user, on_behalf_of) = match on_behalf_of {
            Some((user, obo)) => (Some(user), Some(obo)),
            None => (None, None),
        };
        // The hop in the tenant's audit log (design 9.10, card G-3c), then the called app's
        // telemetry row: metered, and the call does not pass when either record fails (review
        // of B-3b, required change 1; Kimi review, finding 5). A WebSocket recheck is the same
        // call: no new record or row. The app gateway sends no final status back, so this row
        // has none (backlog T-255).
        if !recheck {
            self.audit_hop(
                &caller,
                user,
                target_app,
                target_dep.id,
                &bt.api,
                &bt.scopes,
                &bt.chain,
                VIA_GATEWAY,
                None,
            )
            .await?;
            let target_id = SourceIdentity {
                tenant,
                app: target_app,
                deployment: target_dep.id,
                environment: RuntimeEnv::Live,
            };
            self.s
                .telemetry
                .record_app_api_call(
                    target_id,
                    bt.caller.app,
                    bt.caller.principal,
                    &bt.api,
                    &bt.scopes,
                    on_behalf_of.is_some(),
                    &bt.chain,
                    VIA_GATEWAY,
                    None,
                    None,
                )
                .await?;
        }
        Ok(AppBindingAnswer::Allowed(AppBindingInfo {
            caller_principal: bt.caller.principal,
            caller_app_id: bt.caller.app,
            api: bt.api,
            scopes: bt.scopes,
            on_behalf_of,
            chain: bt.chain,
            expires_at: bt.exp,
        }))
    }
}

/// The peer address of a log line: the address, or `none` when the request named none.
struct PeerField(Option<std::net::IpAddr>);

impl std::fmt::Display for PeerField {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some(ip) => ip.fmt(f),
            None => f.write_str("none"),
        }
    }
}

/// The path of an app-to-app call (`ruum.source` of its telemetry row, `data.via` of its audit
/// record): the internal gateway, or the app gateway with an `app_binding` token.
pub const VIA_INTERNAL_GATEWAY: &str = "internal_gateway";
pub const VIA_GATEWAY: &str = "gateway";

enum ApiAuthFailure {
    Gone,
    Denied,
    /// A usage cap stops the calling or the called app (card I-8).
    OverLimit,
    RateLimited(u64),
}

/// The scopes the called app's live manifest allows a caller of `env`: `scopes` for a live
/// caller; for a preview, its `preview_scopes` within `scopes` (decision 0006-5), read at every
/// call so that narrowing them takes effect for running previews (Kimi review of B-3b, finding
/// 2).
fn caller_scope_cap(
    api: &super::apis::ManifestApi,
    env: AppEnv,
) -> std::collections::BTreeSet<&str> {
    let all = api.scopes.iter().map(String::as_str);
    match env {
        AppEnv::Live => all.collect(),
        AppEnv::Preview => all
            .filter(|s| api.preview_scopes.iter().any(|p| p == s))
            .collect(),
    }
}

/// The lifetime of the `Ruum-User` of an internal gateway call.
pub const APP_CALL_USER_TOKEN_SECONDS: i64 = 60;

fn is_empty_slice(s: &[String]) -> bool {
    s.is_empty()
}

/// The claims of the `Ruum-User` of an internal gateway call (`contracts/apps/user-token.
/// schema.json`, `actor: app`).
#[derive(serde::Serialize)]
struct AppCallUserClaims<'a> {
    iss: &'a str,
    aud: String,
    typ: &'static str,
    env: &'static str,
    sub: String,
    tenant: &'a str,
    roles: Vec<String>,
    node_roles: serde_json::Map<String, Value>,
    actor: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    on_behalf_of: Option<&'a str>,
    api: &'a str,
    scopes: &'a [String],
    #[serde(skip_serializing_if = "is_empty_slice")]
    chain: &'a [String],
    iat: i64,
    exp: i64,
    jti: String,
}

/// Signs the `Ruum-User` of an allowed internal gateway call with the platform user-token key
/// (review of B-3b, required change 3).
fn sign_app_call_user_token(
    key: &crate::apps::workload_tokens::Ed25519Key,
    issuer: &str,
    caller: &Caller,
    auth: &AuthorizedApiBinding,
) -> Result<String> {
    let now = crate::now().unix_timestamp();
    key.sign(&AppCallUserClaims {
        iss: issuer,
        aud: format!("app:{}", auth.target_app_id.0),
        typ: "app_user",
        env: "live",
        sub: format!("app:{}", caller.principal),
        tenant: &auth.tenant_slug,
        roles: Vec::new(),
        node_roles: serde_json::Map::new(),
        actor: "app",
        on_behalf_of: auth.on_behalf_of.as_deref(),
        api: &auth.api,
        scopes: &auth.scopes,
        chain: &auth.chain,
        iat: now,
        exp: now + APP_CALL_USER_TOKEN_SECONDS,
        jti: Uuid::now_v7().to_string(),
    })
}

struct AuthorizedApiBinding {
    binding_id: Uuid,
    target_app_id: NodeId,
    target_deployment_id: Uuid,
    target_sandbox: bool,
    tenant_slug: String,
    api: String,
    scopes: Vec<String>,
    /// The delegated user (platform ID), for the audit log only; never sent to an app.
    user: Option<UserId>,
    on_behalf_of: Option<String>,
    chain: Vec<String>,
    sealed_user: Option<Uuid>,
    sealed_agent: Option<Uuid>,
}

/// `500` of an internal route: logged without values.
pub fn internal_error(what: &str, e: &Error) -> ApiError {
    tracing::error!(target: "ruum::runtime_api", error = %e, "{what} failed");
    ApiError::new(ErrorCode::Internal, "the core could not answer")
}
