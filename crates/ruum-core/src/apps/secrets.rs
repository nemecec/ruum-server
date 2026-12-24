//! App secrets (card W-4; design 9.9 and 9.12 point 3; `docs/STEP3.md` area 1 rule 7;
//! decisions 0006-5 and 0006-7): `listAppSecrets`, `setAppSecret`, `rotateAppSecret`,
//! `deleteAppSecret`, the values a sandbox gets at start, generated values, scheduled rotation.
//!
//! # Where values live
//!
//! A value is stored only sealed ([`SecretStore`], table `app_secret_values` of migration 0022;
//! [`memory::MemorySecretStore`] in tests): AES-256-GCM under the key of the app
//! ([`crate::privacy::keys::TenantKeys::app_secrets_key`]: derived from the tenant's own random
//! app secrets key, which only the persistent key-encryption key unwraps; never from the
//! pseudonym key, whose plain copies live on the data cluster, review of W-4 finding 1). The
//! additional authenticated data names the tenant, the app, the secret, the environment and the
//! version, so a sealed value copied to another row does not open. `app_secrets` holds names
//! and state only. A database writer without the key-encryption key can delete values, roll a
//! row back, or turn on the `preview` column (then previews get the live entered value), but
//! cannot read or move a value. (The card named OpenBao KV v2; staging has no OpenBao yet,
//! backlog KEK-1; a move re-seals every row in one job.)
//!
//! # What nobody gets back
//!
//! No operation returns a value: `listAppSecrets` and `rotateAppSecret` answer names and state
//! ([`AppSecretView`]), `setAppSecret` and `deleteAppSecret` answer `204`. A request body is
//! read by hand ([`SetSecretInput::parse`]), so no error message quotes it; the idempotency
//! layer keeps no hash of it (`ruum-api` `auth.rs`). The journal entry `app.secret_changed`
//! names the secret, its kind and the action. No `tracing` event here carries a value, and
//! [`SealedValue`] prints only its length.
//!
//! # Who gets a value
//!
//! Only a sandbox, at its start, through the runtime driver's per-run launch channel (the
//! supervisor of card I6-20 on Kubernetes: never a Kubernetes Secret, never the pod spec's
//! environment): [`AppService::secret_env_for_start`] makes `EnvVar::secret` entries and the
//! previous values, and the drivers redact every one of them (and the workload token) from the
//! app's output before anything stores it (the supervisor and the driver's ring), and the
//! telemetry pipeline redacts them again (`WorkloadSecretSource` reads the running specs).
//!
//! - The live environment gets every generated value (made on first use) and every entered
//!   value that is set.
//! - A preview gets the preview value of a generated secret (its own value, never the live
//!   one) and an entered value only when a user turned on `preview` for that secret (stored
//!   state; the manifest cannot ask for it, decision 0006-5).
//! - A build gets nothing (`BuildInput` has no field for it).
//! - A generated secret with `overlap` also gives the value before its last rotation as
//!   `RUUM_SECRET_<NAME>_PREVIOUS` until the overlap ends.
//!
//! A change of a live value (set, rotated, removed, or the preview flag) raises the app's secret
//! revision; the sandbox directory reads the revision before it asks for a spec, and its sweep
//! (every 30 seconds) stops an instance whose revision is not the current one, so the next
//! request starts it again with the new values.
//!
//! # Rules of the operations
//!
//! - `listAppSecrets` needs `edit`: the secrets that the live manifest and the open previews
//!   name, and the ones with a stored value.
//! - `setAppSecret` is users only (decision 0006-7) and needs `manage`; it always writes an
//!   `entered` secret. A secret the live manifest declares as generated is `409`, hint
//!   `rotateAppSecret`; a stored generated secret that holds a value (for example one an
//!   agent's preview declared first) is `409`, hint `deleteAppSecret`. A name no manifest names
//!   yet is an `entered` secret (a person can enter a value before the first deploy); the
//!   preview flag alone of such a name, with no stored row, is `404` (it would only make an
//!   empty row). An app keeps at most [`MAX_ENTERED_VALUES`] entered values and
//!   [`MAX_SECRET_NAMES`] stored names (`403 quota_exceeded`; second review of W-4, B).
//! - `rotateAppSecret` needs `manage` (agents within their scope); a generated secret only
//!   (`409`, hint `setAppSecret`).
//! - `deleteAppSecret` is users only and needs `manage`: it deletes every value of the secret
//!   (live and preview, current and previous) and its stored row, which frees its place of
//!   [`MAX_SECRET_NAMES`]. The row's version counter and revision go into the app's floor, so a
//!   version is still never used twice for a name and the app's revision never goes back. A
//!   live deployment whose manifest names an entered secret then starts without it; the next
//!   publish needs a value again. A stored secret without a live value that no manifest (live
//!   or any open preview) declares any more, for example a generated name of an ended preview,
//!   is dropped the same way by the sweeper, by the next preview and by `setAppSecret` of a
//!   new name at the limit (Kimi re-check r1 of W-4, finding 3).
//! - A deployment whose manifest names a secret with another kind than the stored one is `409
//!   conflict` (hint `deleteAppSecret`) while the stored secret holds a value; a stored secret
//!   without any value takes the kind of its next write, so `deleteAppSecret` clears the
//!   conflict (review of W-4, finding 2). A key pair generator is `409 secrets_not_ready` (not
//!   built). A publish of a manifest whose entered secret has no value is `409 conflict` (hint
//!   `secret_missing`, the name in `error.details.secret`), also before an agent's approval.
//! - A generated secret with `rotate` is rotated by the sweep when it is due, with the app as
//!   actor ([`AppService::rotate_due_secrets`]). A publish applies the new manifest's options
//!   to a secret that has a value, under the app's live switch: a new or changed `rotate`
//!   schedules the next rotation from the last one, a removed `rotate` stops it when it is due
//!   (the sweeper reads the live manifest, no rotation then), and a changed
//!   generator is recorded for the next rotation (`rotateAppSecret` or the schedule). No value
//!   changes at a publish; a publish that fails puts the live manifest's options back, and one
//!   whose options cannot be written does not go live (review of W-4, finding 3; second
//!   review, A; Kimi re-check r1, round 4). Rotations take the same switch.

pub mod memory;
pub mod postgres;

#[cfg(test)]
mod conformance;
#[cfg(test)]
mod tests;

use super::AppService;
use super::store::Environment;
use crate::actor::{Actor, Context};
use crate::authz::{self, Role};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId};
use crate::paging::PageRequest;
use crate::privacy::keys::TenantKeys;
use crate::runtime::{EnvVar, SecretValue};
use crate::telemetry::secrets::SecretMatcher;
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use async_trait::async_trait;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use time::OffsetDateTime;

/// The longest value in characters (`SetAppSecretRequest.value.maxLength`).
pub const MAX_VALUE_CHARS: usize = 8192;
/// The most entered secrets with a value per app (review of W-4, finding 5): a manifest names
/// at most 50 secrets, so this leaves room for values entered before a deploy. A new value past
/// it is `403 quota_exceeded`; a deleted value frees its place.
pub const MAX_ENTERED_VALUES: usize = 100;
/// The most stored secret rows (names) per app, with or without a value, generated or entered
/// (second review of W-4, B): a new name past it is `403 quota_exceeded`; a name that has a
/// row stays usable, and `deleteAppSecret` frees a place. Four previews of 50 generated names
/// fit.
pub const MAX_SECRET_NAMES: usize = 200;
/// How far a scheduled rotation that failed moves its next try (review of W-4, finding 4).
pub const ROTATION_RETRY: time::Duration = time::Duration::hours(1);
/// The key that seals the values (`app_secret_values.key_id`).
pub const KEY_ID: &str = "tenant-key:v1";
/// How long a value replaced by a new one is still redacted from the logs (and kept sealed).
pub const PREVIOUS_KEPT: time::Duration = time::Duration::days(7);
/// How often a value write reads again after a concurrent write took its version.
const WRITE_TRIES: usize = 3;
/// The most due rotations one sweep round takes.
const DUE_BATCH: u32 = 200;
/// The page size when the declarations of the open previews are read (all pages are read).
const PREVIEWS_READ: u32 = 100;
/// The length of an AES-GCM nonce.
const NONCE_LEN: usize = 12;

// ---------------------------------------------------------------------------- kinds

/// `AppSecret.kind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretKind {
    Generated,
    Entered,
}

impl SecretKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SecretKind::Generated => "generated",
            SecretKind::Entered => "entered",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "generated" => Some(SecretKind::Generated),
            "entered" => Some(SecretKind::Entered),
            _ => None,
        }
    }
}

/// The generators that are built: random bytes, given as lower-case hex.
const RANDOM_GENERATORS: &[(&str, usize)] = &[
    ("random-16-bytes", 16),
    ("random-32-bytes", 32),
    ("random-64-bytes", 64),
];

/// The number of random bytes of a built generator, `None` for one that is not built
/// (`ed25519-keypair`, `rsa-3072-keypair`).
pub fn random_bytes_of(generator: &str) -> Option<usize> {
    RANDOM_GENERATORS
        .iter()
        .find(|(g, _)| *g == generator)
        .map(|(_, n)| *n)
}

/// A secret as a manifest declares it (or as `setAppSecret` makes it: entered).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Declared {
    pub name: String,
    pub kind: SecretKind,
    pub generator: Option<String>,
    pub rotate_days: Option<i32>,
    pub overlap_hours: Option<i32>,
}

impl Declared {
    /// An entered secret without options.
    pub fn entered(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            kind: SecretKind::Entered,
            generator: None,
            rotate_days: None,
            overlap_hours: None,
        }
    }
}

/// `30d` -> 30.
fn days(s: &str) -> Option<i32> {
    s.strip_suffix('d')?.parse().ok().filter(|d| *d >= 1)
}

/// `24h` -> 24, `2d` -> 48.
fn hours(s: &str) -> Option<i32> {
    if let Some(h) = s.strip_suffix('h') {
        h.parse().ok().filter(|h| *h >= 1)
    } else {
        days(s).and_then(|d| d.checked_mul(24))
    }
}

/// The secrets of a (validated) manifest, sorted by name: a list of names is `entered` each,
/// the long form says `generate` or `entered`.
pub fn declared(manifest: &Value) -> Vec<Declared> {
    let mut out = Vec::new();
    match manifest.get("secrets") {
        Some(Value::Array(names)) => {
            for n in names.iter().filter_map(Value::as_str) {
                out.push(Declared::entered(n));
            }
        }
        Some(Value::Object(map)) => {
            for (name, spec) in map {
                if let Some(g) = spec.get("generate").and_then(Value::as_str) {
                    out.push(Declared {
                        name: name.clone(),
                        kind: SecretKind::Generated,
                        generator: Some(g.to_owned()),
                        rotate_days: spec.get("rotate").and_then(Value::as_str).and_then(days),
                        overlap_hours: spec
                            .get("overlap")
                            .and_then(Value::as_str)
                            .and_then(hours)
                            .map(|h| h.min(8760)),
                    });
                } else {
                    out.push(Declared::entered(name));
                }
            }
        }
        _ => {}
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out.dedup_by(|a, b| a.name == b.name);
    out
}

/// The secret-name rule of the manifest and of `AppSecretName`.
pub fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_uppercase()
        && b.iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'_')
        && !name.starts_with("RUUM_")
        && name != "PORT"
}

/// The parts of a manifest's secrets that the card did not build refuse the deployment (fail
/// closed): the key pair generators.
pub(crate) fn refuse_unbuilt(m: &Value) -> Result<()> {
    for d in declared(m) {
        if let Some(g) = d.generator.as_deref()
            && random_bytes_of(g).is_none()
        {
            return Err(super::deployments::not_ready(
                "key pair secrets (ed25519-keypair, rsa-3072-keypair)",
                "secrets_not_ready",
                &format!("/secrets/{}/generate", d.name),
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------- store

/// A sealed value: nonce, ciphertext and tag. `Debug` prints its length only.
#[derive(Clone, PartialEq, Eq)]
pub struct SealedValue {
    pub name: String,
    pub environment: Environment,
    pub version: i32,
    pub sealed: Vec<u8>,
    /// `None`: the current value. A previous value is kept until then.
    pub expires_at: Option<OffsetDateTime>,
}

impl fmt::Debug for SealedValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SealedValue")
            .field("name", &self.name)
            .field("environment", &self.environment)
            .field("version", &self.version)
            .field("len", &self.sealed.len())
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// A row of `app_secrets`: names and state, never a value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretRow {
    pub tenant_id: TenantId,
    pub app_node_id: NodeId,
    pub name: String,
    pub kind: SecretKind,
    pub preview: bool,
    pub generator: Option<String>,
    pub rotate_days: Option<i32>,
    pub overlap_hours: Option<i32>,
    /// The version of the current live value (`vault_version`); `None` without one.
    pub version: Option<i32>,
    pub set_at: Option<OffsetDateTime>,
    pub rotated_at: Option<OffsetDateTime>,
    pub next_rotation_at: Option<OffsetDateTime>,
    pub set_by: Option<Actor>,
    pub changed_at: Option<OffsetDateTime>,
    /// Grows by one with each change of the live state (value, preview flag, removal).
    pub revision: i64,
    /// The highest version any value of this secret had (both environments); never lowered.
    pub max_version: i32,
}

/// What a write changes.
#[derive(Clone)]
pub enum Change {
    /// A new current value of `environment`. The current one becomes the previous value until
    /// `previous_until` (`None`: it goes), and an older previous value goes. For `live` the
    /// row's version, `set_at` (or `rotated_at` when `rotated`), `set_by`, `changed_at` and
    /// `next_rotation_at` follow.
    Value {
        environment: Environment,
        sealed: Vec<u8>,
        /// The version the value was sealed for (part of its additional authenticated data):
        /// one more than the row's `max_version`. Another version is `409 conflict` (hint
        /// `secret_changed`): a concurrent write won; read again (Kimi review of W-4,
        /// findings 1 and 5).
        version: i32,
        previous_until: Option<OffsetDateTime>,
        rotated: bool,
        next_rotation_at: Option<OffsetDateTime>,
    },
    /// The preview flag (users only). When it changes, `changed_at` follows and the store
    /// writes the `preview_changed` entry ([`preview_event`]).
    Preview(bool),
    /// Every value goes (live and preview) and the row goes too (`deleteAppSecret`): its
    /// `max_version` and its revision (plus one) go into the app's floor ([`SecretStore::floor`]),
    /// so a new row of the name takes versions above every old one and the app's revision still
    /// grows (second review of W-4, B). On a missing row it does nothing.
    Remove,
    /// As [`Change::Remove`], but only for a row without a live value: the cleanup of rows that
    /// no manifest declares any more, for example the generated names of ended previews
    /// ([`AppService::drop_unused_secrets`]; Kimi re-check r1 of W-4, finding 3). It raises the
    /// app's revision as a removal does, so an instance that still held a pruned preview value
    /// restarts and gets the value made again. On a row with a live value it does nothing.
    Prune,
    /// The scheduled rotation stops (`next_rotation_at` goes); nothing else changes.
    Unschedule,
    /// The live declaration's options (generator, `rotate`, `overlap`) on a row that keeps its
    /// value, at a publish (review of W-4, finding 3): `next_rotation_at` follows a new or
    /// changed `rotate` (from the last generation or rotation) and stays for an unchanged or a
    /// removed one (the sweeper stops a schedule that the live manifest no longer asks for when
    /// it is due, without a rotation; Kimi re-check r1 of W-4, round 5). No value and no
    /// revision change.
    Options,
    /// The scheduled rotation moves to this time, nothing else (a due rotation that failed
    /// backs off, review of W-4 finding 4). Always with [`Write::if_due`]; the only change that
    /// does not compare kinds, because a failing item may not have a readable declaration.
    Postpone(OffsetDateTime),
}

impl fmt::Debug for Change {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Change::Value {
                environment,
                sealed,
                rotated,
                ..
            } => f
                .debug_struct("Value")
                .field("environment", environment)
                .field("len", &sealed.len())
                .field("rotated", rotated)
                .finish_non_exhaustive(),
            Change::Preview(p) => f.debug_tuple("Preview").field(p).finish(),
            Change::Remove => f.write_str("Remove"),
            Change::Prune => f.write_str("Prune"),
            Change::Unschedule => f.write_str("Unschedule"),
            Change::Options => f.write_str("Options"),
            Change::Postpone(t) => f.debug_tuple("Postpone").field(t).finish(),
        }
    }
}

/// One write of a secret: the row as declared (made when missing by a value or a preview flag,
/// with its counter at the app's floor; past [`MAX_SECRET_NAMES`] rows that is `403
/// quota_exceeded`; the other changes do nothing on a missing row; a stored row of another
/// kind is `409 conflict`), the change and the `data` of its `app.secret_changed` entry (none
/// for a preview value).
#[derive(Clone, Debug)]
pub struct Write {
    pub declared: Declared,
    pub change: Change,
    pub event: Option<Value>,
    /// The preview flag too, in the same transaction (`setAppSecret` with `value` and
    /// `preview`; Kimi review of W-4, finding 4). Like [`Change::Preview`], the store writes the
    /// `preview_changed` entry only when the flag changes.
    pub also_preview: Option<bool>,
    /// Only when the row's `next_rotation_at` is still this (a scheduled rotation claims its
    /// slot; another replica that rotated first makes it `409 conflict`, hint
    /// `rotation_taken`; Kimi review of W-4, finding 3).
    pub if_due: Option<OffsetDateTime>,
}

impl Write {
    /// A write without the optional parts.
    pub fn new(declared: Declared, change: Change, event: Option<Value>) -> Self {
        Self {
            declared,
            change,
            event,
            also_preview: None,
            if_due: None,
        }
    }
}

/// The `409` of a value write whose version another write took first.
pub(crate) fn version_conflict(name: &str) -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            format!("the secret {name} changed at the same time"),
        )
        .with_hint("secret_changed"),
    )
}

/// The `409` of a scheduled rotation that another process did first.
pub(crate) fn rotation_taken(name: &str) -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            format!("the rotation of {name} was done by another process"),
        )
        .with_hint("rotation_taken"),
    )
}

/// Whether an error is the `409` with this hint.
fn is_conflict(e: &Error, hint: &str) -> bool {
    matches!(e, Error::Api(a) if a.code == ErrorCode::Conflict && a.hint.as_deref() == Some(hint))
}

/// The version a new value of `name` gets: one more than the highest version the secret ever
/// used in either environment (`app_secrets.max_version`, never lowered), or for a name without
/// a row one more than the app's floor (the highest version of every deleted row), so a version
/// is never used twice and an old sealed value cannot come back under it (Kimi re-check of W-4;
/// second review, B).
async fn next_version(
    store: &dyn SecretStore,
    tenant: TenantId,
    app: NodeId,
    rows: &[SecretRow],
    name: &str,
) -> Result<i32> {
    let counter = match rows.iter().find(|r| r.name == name) {
        Some(r) => r.max_version,
        None => store.floor(tenant, app).await?,
    };
    Ok(counter + 1)
}

/// Whether a write may make a missing row: a value or a preview flag. Every other change does
/// nothing on a missing row.
pub(crate) fn makes_row(change: &Change) -> bool {
    matches!(change, Change::Value { .. } | Change::Preview(_))
}

/// The rows and the sealed values of app secrets (see the module docs). Every method filters
/// by the tenant; a write stores its row, its values and its journal entry in one transaction.
#[async_trait]
pub trait SecretStore: Send + Sync {
    /// The rows of an app, sorted by name.
    async fn rows(&self, tenant: TenantId, app: NodeId) -> Result<Vec<SecretRow>>;

    /// The stored values of an app (every version, current and previous).
    async fn values(&self, tenant: TenantId, app: NodeId) -> Result<Vec<SealedValue>>;

    /// Applies a write (see [`Write`]); the row after it.
    async fn write(&self, ctx: &Context, app: NodeId, w: Write) -> Result<SecretRow>;

    /// The secret revision of an app: the sum of its rows' revisions and of its floor's, which
    /// grows with every change of a live value or a preview flag and with every deleted row (the
    /// sandbox sweep compares it).
    async fn revision(&self, tenant: TenantId, app: NodeId) -> Result<i64>;

    /// [`Self::revision`] and the sum of the rows' version counters, which a preview value raises
    /// too: another answer after every change of a value in either environment (the redaction
    /// cache compares it).
    async fn values_revision(&self, tenant: TenantId, app: NodeId) -> Result<(i64, i64)>;

    /// The app's version floor: the highest `max_version` of every row that
    /// [`Change::Remove`] deleted (`0` without one). A new row starts its counter there.
    async fn floor(&self, tenant: TenantId, app: NodeId) -> Result<i32>;

    /// The secrets of every tenant whose rotation is due at `now`, oldest first, with their
    /// `next_rotation_at` (for [`Write::if_due`]).
    async fn due(
        &self,
        now: OffsetDateTime,
        limit: u32,
    ) -> Result<Vec<(TenantId, NodeId, String, OffsetDateTime)>>;

    /// Deletes the rows and values of an app (its purge).
    async fn delete_app(&self, tenant: TenantId, app: NodeId) -> Result<()>;
}

/// The `409` of a stored secret whose kind is not the declared one.
pub(crate) fn kind_conflict(name: &str, stored: SecretKind) -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            format!(
                "the secret {name} is stored as {}, and app.yaml declares it otherwise",
                stored.as_str()
            ),
        )
        .with_hint("deleteAppSecret")
        .with_details(json!({ "secret": name, "pointer": format!("/secrets/{name}") })),
    )
}

/// The `403` of a new entered value past [`MAX_ENTERED_VALUES`].
pub(crate) fn too_many_values() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::QuotaExceeded,
            format!("an app keeps at most {MAX_ENTERED_VALUES} entered secret values"),
        )
        .with_hint("delete the value of a secret the app no longer uses (deleteAppSecret)"),
    )
}

/// The `403` of a new secret name past [`MAX_SECRET_NAMES`].
pub(crate) fn too_many_names() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::QuotaExceeded,
            format!("an app keeps at most {MAX_SECRET_NAMES} secret names"),
        )
        .with_hint("delete a secret the app no longer uses (deleteAppSecret)"),
    )
}

/// Whether the stored row holds any value (live or preview, current or previous).
pub(crate) fn holds_value(row: &SecretRow, values: &[SealedValue]) -> bool {
    row.version.is_some() || values.iter().any(|v| v.name == row.name)
}

/// The `data` of the `app.secret_changed` entry of a preview flag change.
pub fn preview_event(name: &str, preview: bool) -> Value {
    let mut data = event_data(name, SecretKind::Entered, "preview_changed");
    data["preview"] = json!(preview);
    data
}

/// The `data` of `app.secret_changed`.
pub fn event_data(name: &str, kind: SecretKind, action: &str) -> Value {
    json!({ "name": name, "kind": kind.as_str(), "action": action })
}

// ---------------------------------------------------------------------------- sealing

/// Seals and opens the values of one app with its key. No `Debug`, no `Clone`.
pub(crate) struct Sealer {
    cipher: Aes256Gcm,
    tenant: TenantId,
    app: NodeId,
}

impl Sealer {
    fn new(key: &crate::privacy::PseudonymKey, tenant: TenantId, app: NodeId) -> Self {
        Self {
            cipher: Aes256Gcm::new(key.as_bytes().into()),
            tenant,
            app,
        }
    }

    /// Binds a sealed value to its tenant, app, name, environment and version, so a value
    /// moved to another row (also the previous row of the same secret) does not open.
    fn aad(&self, name: &str, env: Environment, version: i32) -> String {
        format!(
            "ruum-app-secret:v1:{}:{}:{name}:{}:{version}",
            self.tenant,
            self.app,
            env.as_str()
        )
    }

    pub(crate) fn seal(
        &self,
        name: &str,
        env: Environment,
        version: i32,
        value: &str,
    ) -> Result<Vec<u8>> {
        let mut nonce = [0u8; NONCE_LEN];
        rand::fill(&mut nonce[..]);
        let aad = self.aad(name, env, version);
        let ct = self
            .cipher
            .encrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: value.as_bytes(),
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| Error::Internal("app secret: the value could not be sealed".into()))?;
        let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    pub(crate) fn open(&self, v: &SealedValue) -> Result<SecretValue> {
        if v.sealed.len() < NONCE_LEN + 16 {
            return Err(Error::Internal(
                "app secret: a sealed value is too short".into(),
            ));
        }
        let (nonce, ct) = v.sealed.split_at(NONCE_LEN);
        let nonce: [u8; NONCE_LEN] = nonce
            .try_into()
            .map_err(|_| Error::Internal("app secret: a bad nonce".into()))?;
        let aad = self.aad(&v.name, v.environment, v.version);
        let plain = self
            .cipher
            .decrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: ct,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| {
                Error::Internal(format!(
                    "app secret: the value of {} does not open with the app's key",
                    v.name
                ))
            })?;
        let text = String::from_utf8(plain)
            .map_err(|_| Error::Internal("app secret: a value is not UTF-8".into()))?;
        Ok(SecretValue::new(text))
    }
}

/// A new value of a built generator: random bytes as lower-case hex.
fn generate(generator: &str) -> Result<String> {
    let n = random_bytes_of(generator).ok_or_else(|| {
        super::deployments::not_ready(
            "key pair secrets (ed25519-keypair, rsa-3072-keypair)",
            "secrets_not_ready",
            "/secrets",
        )
    })?;
    let mut bytes = vec![0u8; n];
    rand::fill(&mut bytes[..]);
    let out = hex::encode(&bytes);
    bytes.fill(0);
    Ok(out)
}

/// The secret part of the area: the store and the tenant keys.
pub struct AppSecrets {
    store: Arc<dyn SecretStore>,
    keys: Arc<TenantKeys>,
    /// The opened values of recent apps for the telemetry redaction (card G-2), and the browser
    /// matcher built from them (backlog T-178).
    redaction: std::sync::Mutex<RedactionCache>,
    /// One cache miss of a tenant opens values at a time, so a slow load holds up only its own
    /// tenant (backlog T-177).
    redaction_loads: std::sync::Mutex<RedactionLoads>,
    /// The misses that open values at once in this process ([`REDACTION_LOADS`]).
    redaction_open: tokio::sync::Semaphore,
}

/// How long opened values are kept: a timer drops them after it, also when no batch comes. The
/// cache is keyed on the app's secret revision, so a new value is hidden from the next batch on,
/// whichever server took it, and a write or a purge of the app on this server drops the entry at
/// once.
pub const REDACTION_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(5);

/// The most apps whose opened values are kept at once; a full cache starts again empty.
pub const REDACTION_CACHE_APPS: usize = 1024;

/// The most bytes of opened values kept at once over all apps (Kimi re-check of the G-2 review
/// fixes, finding 2): together with [`REDACTION_CACHE_TTL`] it bounds how much plain text stays in
/// memory. A set larger than this is used once and not kept.
pub const REDACTION_CACHE_BYTES: usize = 32 * 1024 * 1024;

/// The most memory of the kept matchers over all apps. Past it they are dropped and built again;
/// the opened values stay. Provisional.
pub const REDACTION_MATCHER_BYTES: usize = 64 * 1024 * 1024;

/// The most sets of values that cache misses open at once, each of another tenant, so a burst of
/// misses never holds many opened sets (Kimi re-check 2 of the G-2 review fixes, finding 3).
/// Provisional.
pub const REDACTION_LOADS: usize = 8;

struct CachedRedaction {
    /// [`SecretStore::values_revision`].
    revision: (i64, i64),
    opened_at: std::time::Instant,
    values: Arc<Vec<SecretValue>>,
    matcher: Option<Arc<SecretMatcher>>,
}

type RedactionCache = std::collections::HashMap<(TenantId, NodeId), CachedRedaction>;
type RedactionLoads = std::collections::HashMap<TenantId, std::sync::Weak<tokio::sync::Mutex<()>>>;

impl AppSecrets {
    pub fn new(store: Arc<dyn SecretStore>, keys: Arc<TenantKeys>) -> Self {
        Self {
            store,
            keys,
            redaction: std::sync::Mutex::default(),
            redaction_loads: std::sync::Mutex::default(),
            redaction_open: tokio::sync::Semaphore::new(REDACTION_LOADS),
        }
    }

    pub fn store(&self) -> &Arc<dyn SecretStore> {
        &self.store
    }

    fn redaction(&self) -> std::sync::MutexGuard<'_, RedactionCache> {
        self.redaction.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Drops the opened values of an app whose secrets changed or that is gone.
    fn evict_redaction(&self, tenant: TenantId, app: NodeId) {
        self.redaction().remove(&(tenant, app));
    }

    fn drop_expired_redactions(&self) {
        self.redaction()
            .retain(|_, e| e.opened_at.elapsed() < REDACTION_CACHE_TTL);
    }

    fn load_lock(&self, tenant: TenantId) -> Arc<tokio::sync::Mutex<()>> {
        let mut loads = self
            .redaction_loads
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(lock) = loads.get(&tenant).and_then(std::sync::Weak::upgrade) {
            return lock;
        }
        loads.retain(|_, w| w.strong_count() > 0);
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        loads.insert(tenant, Arc::downgrade(&lock));
        lock
    }

    pub(crate) async fn sealer(&self, tenant: TenantId, app: NodeId) -> Result<Sealer> {
        let key = self.keys.app_secrets_key(tenant, app).await?;
        Ok(Sealer::new(&key, tenant, app))
    }
}

/// Removes the rows and values of a purged app (before its `apps` row goes).
pub(crate) struct SecretPurge(pub Arc<AppSecrets>);

#[async_trait]
impl super::provider::PurgeHook for SecretPurge {
    async fn app_purged(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        self.0.store.delete_app(tenant, app).await?;
        self.0.evict_redaction(tenant, app);
        Ok(())
    }
}

// ---------------------------------------------------------------------------- requests

/// `SetAppSecretRequest`, read by hand so that no error message quotes the value.
pub struct SetSecretInput {
    pub value: Option<SecretValue>,
    pub preview: Option<bool>,
}

impl SetSecretInput {
    /// Reads the body. Messages name the field and the rule, never what was sent.
    pub fn parse(body: Value) -> Result<Self> {
        let bad = |msg: &str, pointer: &str| {
            Error::Api(
                ApiError::new(ErrorCode::ValidationFailed, msg)
                    .with_hint("see SetAppSecretRequest in contracts/openapi.yaml")
                    .with_details(json!({ "pointer": pointer })),
            )
        };
        let Value::Object(mut map) = body else {
            return Err(bad("the body must be a JSON object", ""));
        };
        let value = match map.remove("value") {
            None => None,
            Some(Value::String(s)) => {
                let chars = s.chars().count();
                if chars == 0 {
                    return Err(bad("value must not be empty", "/value"));
                }
                if chars > MAX_VALUE_CHARS
                    || s.len() > crate::runtime::redact::MAX_SECRET_VALUE_BYTES
                {
                    return Err(bad("value has at most 8192 characters (16 KiB)", "/value"));
                }
                if s.contains('\0') {
                    return Err(bad(
                        "value must not hold a NUL character (it becomes an environment variable)",
                        "/value",
                    ));
                }
                Some(SecretValue::new(s))
            }
            Some(_) => return Err(bad("value must be a string", "/value")),
        };
        let preview = match map.remove("preview") {
            None => None,
            Some(Value::Bool(b)) => Some(b),
            Some(_) => return Err(bad("preview must be true or false", "/preview")),
        };
        // An unknown field is not named: a client could have put the value in the name.
        if !map.is_empty() {
            return Err(bad(
                "the body has a field that is not part of the request",
                "",
            ));
        }
        if value.is_none() && preview.is_none() {
            return Err(bad("name value or preview", ""));
        }
        Ok(Self { value, preview })
    }
}

// ---------------------------------------------------------------------------- answers

/// `AppSecret`: names and state, never a value.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AppSecretView {
    pub name: String,
    pub kind: SecretKind,
    pub set: bool,
    pub preview: bool,
    pub rotate_days: Option<i32>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub set_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub rotated_at: Option<OffsetDateTime>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub set_by: Option<Actor>,
}

impl AppSecretView {
    fn of_row(r: &SecretRow, declared: Option<&Declared>) -> Self {
        Self {
            name: r.name.clone(),
            kind: r.kind,
            set: r.version.is_some(),
            preview: r.preview,
            rotate_days: declared.map_or(r.rotate_days, |d| d.rotate_days),
            set_at: r.set_at,
            rotated_at: r.rotated_at,
            set_by: r.set_by,
        }
    }

    fn of_declared(d: &Declared) -> Self {
        Self {
            name: d.name.clone(),
            kind: d.kind,
            set: false,
            preview: false,
            rotate_days: d.rotate_days,
            set_at: None,
            rotated_at: None,
            set_by: None,
        }
    }
}

/// The values a sandbox gets at start: the environment entries (all `EnvVar::secret`) and the
/// previous values that are only redacted.
pub struct StartSecrets {
    pub env: Vec<EnvVar>,
    pub previous: Vec<SecretValue>,
}

// ---------------------------------------------------------------------------- operations

/// Not built on this server: no secret store is installed (`setAppSecret` and the others are
/// `409 secrets_not_ready`, as a manifest with secrets).
fn secrets_off() -> Error {
    super::deployments::not_ready("app secrets", "secrets_not_ready", "/secrets")
}

fn valid_name_or_404(name: &str) -> Result<()> {
    if valid_name(name) {
        Ok(())
    } else {
        Err(Error::not_found("secret"))
    }
}

impl AppService {
    /// Turns on app secrets (card W-4): the store and the tenant keys. Without it a manifest
    /// with `secrets` is `409 secrets_not_ready`, and so are the secret operations.
    pub fn set_secrets(&self, secrets: AppSecrets) {
        let secrets = Arc::new(secrets);
        self.deps
            .provider
            .add_purge_hook(Arc::new(SecretPurge(secrets.clone())));
        *self.secrets.write().unwrap_or_else(|e| e.into_inner()) = Some(secrets);
    }

    /// The secret part, when it is on.
    pub fn secrets(&self) -> Option<Arc<AppSecrets>> {
        self.secrets
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn secrets_on(&self) -> Result<Arc<AppSecrets>> {
        self.secrets().ok_or_else(secrets_off)
    }

    /// Every stored value of `app` that has not ended (current and previous, both
    /// environments), for the telemetry pipeline to redact (card G-2: browser events may echo
    /// a secret that an app's API put in an error). Empty when app secrets are off. The values
    /// stay in memory and are never logged.
    ///
    /// The opened values of an app are kept for [`REDACTION_CACHE_TTL`], so a stream of browser
    /// batches does not read and open every value again for each batch (independent review of
    /// G-2, finding 6). The set is bounded by the app's own limits ([`MAX_SECRET_NAMES`],
    /// [`MAX_VALUE_CHARS`]). A batch costs one small query (the revision) when the values are
    /// kept, and two and the values when they are not.
    pub async fn secret_values_for_redaction(
        &self,
        tenant: TenantId,
        app: NodeId,
    ) -> Result<Arc<Vec<SecretValue>>> {
        let Some(secrets) = self.secrets() else {
            return Ok(Arc::default());
        };
        let key = (tenant, app);
        let cached = |revision: (i64, i64)| {
            secrets.drop_expired_redactions();
            secrets
                .redaction()
                .get(&key)
                .filter(|e| e.revision == revision)
                .map(|e| e.values.clone())
        };
        if let Some(values) = cached(secrets.store.values_revision(tenant, app).await?) {
            return Ok(values);
        }
        let lock = secrets.load_lock(tenant);
        let _load = lock.lock().await;
        let _open = secrets
            .redaction_open
            .acquire()
            .await
            .expect("the semaphore is never closed");
        // The revision is read before the values: a write in between makes the kept values newer
        // than their revision, and the next batch then reads them again.
        let revision = secrets.store.values_revision(tenant, app).await?;
        // Another miss of the same app may have filled it while this one waited.
        if let Some(values) = cached(revision) {
            return Ok(values);
        }
        let opened_at = std::time::Instant::now();
        let values = secrets.store.values(tenant, app).await?;
        let now = crate::now();
        let opened: Vec<SecretValue> = if values.is_empty() {
            Vec::new()
        } else {
            let sealer = secrets.sealer(tenant, app).await?;
            values
                .iter()
                .filter(|v| v.expires_at.is_none_or(|t| t > now))
                .map(|v| sealer.open(v))
                .collect::<Result<_>>()?
        };
        let opened = Arc::new(opened);
        let size = |v: &[SecretValue]| v.iter().map(|s| s.expose().len()).sum::<usize>();
        let new_bytes = size(&opened);
        secrets.drop_expired_redactions();
        let mut cache = secrets.redaction();
        cache.remove(&key);
        if new_bytes > REDACTION_CACHE_BYTES {
            return Ok(opened);
        }
        let held: usize = cache.values().map(|e| size(&e.values)).sum();
        if cache.len() >= REDACTION_CACHE_APPS || held + new_bytes > REDACTION_CACHE_BYTES {
            cache.clear();
        }
        cache.insert(
            key,
            CachedRedaction {
                revision,
                opened_at,
                values: opened.clone(),
                matcher: None,
            },
        );
        drop(cache);
        let secrets = Arc::downgrade(&secrets);
        tokio::spawn(async move {
            tokio::time::sleep(REDACTION_CACHE_TTL).await;
            if let Some(secrets) = secrets.upgrade() {
                secrets.drop_expired_redactions();
            }
        });
        Ok(opened)
    }

    /// The browser matcher of `values`, the answer of [`Self::secret_values_for_redaction`]: built
    /// once for each kept set (backlog T-178), and kept and dropped with it.
    pub fn browser_secret_matcher(
        &self,
        tenant: TenantId,
        app: NodeId,
        values: &Arc<Vec<SecretValue>>,
    ) -> Arc<SecretMatcher> {
        let key = (tenant, app);
        let secrets = self.secrets();
        if let Some(matcher) = secrets.as_ref().and_then(|s| {
            s.redaction()
                .get(&key)
                .filter(|e| Arc::ptr_eq(&e.values, values))
                .and_then(|e| e.matcher.clone())
        }) {
            return matcher;
        }
        let matcher = Arc::new(SecretMatcher::for_browser(
            values.iter().map(|s| s.expose()),
        ));
        let Some(secrets) = secrets else {
            return matcher;
        };
        let new_bytes = matcher.heap_bytes();
        let mut cache = secrets.redaction();
        let held: usize = cache
            .values()
            .filter_map(|e| e.matcher.as_ref())
            .map(|m| m.heap_bytes())
            .sum();
        if held + new_bytes > REDACTION_MATCHER_BYTES {
            cache.values_mut().for_each(|e| e.matcher = None);
        }
        if new_bytes <= REDACTION_MATCHER_BYTES
            && let Some(e) = cache.get_mut(&key)
            && Arc::ptr_eq(&e.values, values)
        {
            e.matcher = Some(matcher.clone());
        }
        matcher
    }

    /// The declarations of the live manifest only, by name.
    async fn declared_live(
        &self,
        tenant: TenantId,
        app: NodeId,
    ) -> Result<BTreeMap<String, Declared>> {
        let store = &self.deps.store;
        let mut out = BTreeMap::new();
        if let Some(row) = store.get_app(tenant, app).await?
            && let Some(live) = row.live_deployment_id
            && let Some(dep) = store.get_deployment(tenant, app, live).await?
            && let Some(m) = dep.manifest.as_ref()
        {
            for d in declared(m) {
                out.insert(d.name.clone(), d);
            }
        }
        Ok(out)
    }

    /// The declarations of the live manifest and of the open previews (newest first), by name:
    /// the live one wins, then the newest preview. Every open preview is read: the store
    /// filters ended, failed and superseded previews in the query and this pages through the
    /// rest, so an open preview behind many newer ended ones is never left out (the cleanup,
    /// Kimi re-check r1 of W-4, second round, finding 1; `listAppSecrets` and the checks of a
    /// write, card SEC-2, backlog P-158).
    async fn declared_by_app(
        &self,
        tenant: TenantId,
        app: NodeId,
    ) -> Result<BTreeMap<String, Declared>> {
        let store = &self.deps.store;
        let mut out = BTreeMap::new();
        if let Some(row) = store.get_app(tenant, app).await?
            && let Some(live) = row.live_deployment_id
            && let Some(dep) = store.get_deployment(tenant, app, live).await?
            && let Some(m) = dep.manifest.as_ref()
        {
            for d in declared(m) {
                out.insert(d.name.clone(), d);
            }
        }
        let now = crate::now();
        let mut cursor = None;
        loop {
            // Only the `secrets` of each manifest (card LIM-1, backlog T-129): a row is small.
            let page = store
                .open_preview_secrets(
                    tenant,
                    app,
                    now,
                    PageRequest {
                        limit: Some(PREVIEWS_READ),
                        cursor,
                    },
                )
                .await?;
            for secrets in page.items.into_iter().flatten() {
                for d in declared(&serde_json::json!({ "secrets": secrets })) {
                    out.entry(d.name.clone()).or_insert(d);
                }
            }
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        Ok(out)
    }

    /// The declaration of one secret for a write: the manifests', else the stored row's, else
    /// `404`.
    async fn declaration_of(
        &self,
        tenant: TenantId,
        app: NodeId,
        name: &str,
        rows: &[SecretRow],
    ) -> Result<Declared> {
        if let Some(d) = self.declared_by_app(tenant, app).await?.remove(name) {
            return Ok(d);
        }
        if let Some(r) = rows.iter().find(|r| r.name == name) {
            return Ok(Declared {
                name: r.name.clone(),
                kind: r.kind,
                generator: r.generator.clone(),
                rotate_days: r.rotate_days,
                overlap_hours: r.overlap_hours,
            });
        }
        Err(Error::not_found("secret"))
    }

    /// `listAppSecrets` (see the module docs).
    pub async fn list_app_secrets(&self, ctx: &Context, app: NodeId) -> Result<Vec<AppSecretView>> {
        super::refuse_share_link(ctx)?;
        self.app_node(ctx, app).await?;
        authz::require(&*self.deps.authz, &*self.deps.nodes, ctx, app, Role::Edit).await?;
        let Some(secrets) = self.secrets() else {
            return Ok(Vec::new());
        };
        let declared = self.declared_by_app(ctx.tenant, app).await?;
        let rows = secrets.store.rows(ctx.tenant, app).await?;
        let mut out: BTreeMap<String, AppSecretView> = BTreeMap::new();
        for r in &rows {
            let d = declared.get(&r.name);
            // A stored row that no manifest names is listed while it holds a value.
            if d.is_some() || r.version.is_some() {
                out.insert(r.name.clone(), AppSecretView::of_row(r, d));
            }
        }
        for (name, d) in &declared {
            out.entry(name.clone())
                .or_insert_with(|| AppSecretView::of_declared(d));
        }
        Ok(out.into_values().collect())
    }

    /// The `manage` check of a secret write, after the user-only rule of the operation.
    async fn manage_secret(&self, ctx: &Context, app: NodeId) -> Result<()> {
        super::refuse_share_link(ctx)?;
        let node = self.app_node(ctx, app).await?;
        authz::require(&*self.deps.authz, &*self.deps.nodes, ctx, app, Role::Manage).await?;
        if node.trashed_at.is_some() {
            return Err(Error::Api(
                ApiError::new(ErrorCode::Conflict, "the app is in the trash")
                    .with_hint("restore the app first (restoreNode)"),
            ));
        }
        if self.deps.store.get_app(ctx.tenant, app).await?.is_none() {
            return Err(Error::Api(
                ApiError::new(ErrorCode::Conflict, "the app is still being set up")
                    .with_hint("try again in a few seconds"),
            ));
        }
        Ok(())
    }

    /// `setAppSecret` (see the module docs). Users only; the value is never returned.
    pub async fn set_app_secret(
        &self,
        ctx: &Context,
        app: NodeId,
        name: &str,
        input: SetSecretInput,
    ) -> Result<()> {
        if !ctx.actor.is_user() {
            return Err(Error::user_required());
        }
        self.manage_secret(ctx, app).await?;
        valid_name_or_404(name)?;
        let secrets = self.secrets_on()?;
        // Under the live switch: a publish checks the stored kinds again under it, so a secret
        // never changes kind between that check and the switch (Kimi re-check r1 of W-4,
        // round 6).
        let _switch = self.lock_live_switch(ctx.tenant, app).await?;
        let rows = secrets.store.rows(ctx.tenant, app).await?;
        // A secret the live manifest declares as generated gets its value from Ruum.
        if self
            .declared_live(ctx.tenant, app)
            .await?
            .get(name)
            .is_some_and(|d| d.kind == SecretKind::Generated)
        {
            return Err(Error::Api(
                ApiError::new(
                    ErrorCode::Conflict,
                    format!("{name} is a generated secret: Ruum makes its value"),
                )
                .with_hint("rotateAppSecret"),
            ));
        }
        // A stored generated secret that holds a value (for example one an agent's preview
        // declared first) is cleared by deleteAppSecret; a stored row without a value becomes
        // entered with this write (review of W-4, finding 2). A preview manifest cannot make
        // a secret generated against the person: setAppSecret always writes an entered secret.
        if let Some(r) = rows
            .iter()
            .find(|r| r.name == name && r.kind == SecretKind::Generated)
        {
            let values = secrets.store.values(ctx.tenant, app).await?;
            if holds_value(r, &values) {
                return Err(kind_conflict(name, r.kind));
            }
        }
        // A new name at the limit of names: the rows that nothing declares any more go first
        // (Kimi re-check r1 of W-4, third round, finding 1).
        if !rows.iter().any(|r| r.name == name) && rows.len() >= MAX_SECRET_NAMES {
            self.drop_unused_secrets(ctx.tenant, app, &[]).await?;
        }
        let d = Declared::entered(name);
        // A preview flag the request names is always written; the store decides under the
        // row lock whether it changed and writes its entry then (Kimi re-check of W-4, 4).
        let Some(value) = input.value else {
            if let Some(p) = input.preview {
                // The flag alone of a name with no row and no declaration would only make an
                // empty row (second review of W-4, B): unknown.
                if !rows.iter().any(|r| r.name == name)
                    && !self
                        .declared_by_app(ctx.tenant, app)
                        .await?
                        .contains_key(name)
                {
                    return Err(Error::not_found("secret"));
                }
                secrets
                    .store
                    .write(ctx, app, Write::new(d, Change::Preview(p), None))
                    .await?;
            }
            return Ok(());
        };
        // The value and the flag in one transaction (Kimi review of W-4, finding 4). The
        // version is part of the sealed value's binding; a concurrent write takes it first
        // and this one reads again (finding 1).
        let sealer = secrets.sealer(ctx.tenant, app).await?;
        let mut last = None;
        for _ in 0..WRITE_TRIES {
            // The rows first, then the values: a write in between moves the row's version
            // counter, and the store refuses this write.
            let rows = secrets.store.rows(ctx.tenant, app).await?;
            let values = secrets.store.values(ctx.tenant, app).await?;
            let version = next_version(&*secrets.store, ctx.tenant, app, &rows, name).await?;
            let sealed = sealer.seal(name, Environment::Live, version, value.expose())?;
            // Whether a current value exists comes from the same snapshot as the version, which
            // the store checks (Kimi re-check of W-4, new finding 2).
            let had = values.iter().any(|v| {
                v.name == name && v.environment == Environment::Live && v.expires_at.is_none()
            });
            let mut w = Write::new(
                d.clone(),
                Change::Value {
                    environment: Environment::Live,
                    sealed,
                    version,
                    previous_until: had.then_some(crate::now() + PREVIOUS_KEPT),
                    rotated: false,
                    next_rotation_at: None,
                },
                Some(event_data(name, SecretKind::Entered, "entered")),
            );
            w.also_preview = input.preview;
            match secrets.store.write(ctx, app, w).await {
                Ok(_) => {
                    secrets.evict_redaction(ctx.tenant, app);
                    return Ok(());
                }
                Err(e) if is_conflict(&e, "secret_changed") => last = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(last.unwrap_or_else(|| version_conflict(name)))
    }

    /// `rotateAppSecret` (see the module docs): the secret's new state.
    pub async fn rotate_app_secret(
        &self,
        ctx: &Context,
        app: NodeId,
        name: &str,
    ) -> Result<AppSecretView> {
        self.manage_secret(ctx, app).await?;
        valid_name_or_404(name)?;
        let secrets = self.secrets_on()?;
        // Under the live switch: a publish that applies new options to the secret
        // ([`Self::follow_live_secrets`]) never runs between the read of the declaration and
        // the write, so a rotation never writes the options of a release that is no longer live
        // (Kimi re-check r1 of W-4, second round, finding 3).
        let _switch = self.lock_live_switch(ctx.tenant, app).await?;
        let rows = secrets.store.rows(ctx.tenant, app).await?;
        let d = self.declaration_of(ctx.tenant, app, name, &rows).await?;
        if d.kind != SecretKind::Generated {
            return Err(Error::Api(
                ApiError::new(
                    ErrorCode::Conflict,
                    format!("{name} is an entered secret: a person enters its value"),
                )
                .with_hint("setAppSecret"),
            ));
        }
        let mut last = None;
        for _ in 0..WRITE_TRIES {
            let rows = secrets.store.rows(ctx.tenant, app).await?;
            let values = secrets.store.values(ctx.tenant, app).await?;
            match self
                .write_generated(
                    ctx,
                    &secrets,
                    app,
                    &d,
                    (&rows, &values),
                    Environment::Live,
                    true,
                    None,
                )
                .await
            {
                Ok(row) => return Ok(AppSecretView::of_row(&row, Some(&d))),
                Err(e) if is_conflict(&e, "secret_changed") => last = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(last.unwrap_or_else(|| version_conflict(name)))
    }

    /// `deleteAppSecret` (see the module docs). Users only.
    pub async fn delete_app_secret(&self, ctx: &Context, app: NodeId, name: &str) -> Result<()> {
        if !ctx.actor.is_user() {
            return Err(Error::user_required());
        }
        self.manage_secret(ctx, app).await?;
        valid_name_or_404(name)?;
        let secrets = self.secrets_on()?;
        // Under the live switch, as setAppSecret (Kimi re-check r1 of W-4, round 6).
        let _switch = self.lock_live_switch(ctx.tenant, app).await?;
        let rows = secrets.store.rows(ctx.tenant, app).await?;
        let Some(row) = rows.iter().find(|r| r.name == name) else {
            // A name that a manifest declares has no value to delete; any other is unknown.
            return match self
                .declared_by_app(ctx.tenant, app)
                .await?
                .contains_key(name)
            {
                true => Ok(()),
                false => Err(Error::not_found("secret")),
            };
        };
        let has_value = row.version.is_some()
            || secrets
                .store
                .values(ctx.tenant, app)
                .await?
                .iter()
                .any(|v| v.name == name);
        // The row goes too, also without a value, so its place of MAX_SECRET_NAMES is free
        // again (second review of W-4, B). The entry is written when a value or the preview
        // flag went.
        let event = (has_value || row.preview).then(|| event_data(name, row.kind, "removed"));
        let d = Declared {
            name: row.name.clone(),
            kind: row.kind,
            generator: row.generator.clone(),
            rotate_days: row.rotate_days,
            overlap_hours: row.overlap_hours,
        };
        secrets
            .store
            .write(ctx, app, Write::new(d, Change::Remove, event))
            .await?;
        secrets.evict_redaction(ctx.tenant, app);
        Ok(())
    }

    /// A new value of a generated secret in `env` (a rotation when one exists and `rotate`),
    /// sealed for the next version of `state` (the rows and values read just before). A
    /// concurrent write is `409` (hint `secret_changed`); `if_due` claims a scheduled rotation.
    #[allow(clippy::too_many_arguments)]
    async fn write_generated(
        &self,
        ctx: &Context,
        secrets: &AppSecrets,
        app: NodeId,
        d: &Declared,
        state: (&[SecretRow], &[SealedValue]),
        env: Environment,
        rotate: bool,
        if_due: Option<OffsetDateTime>,
    ) -> Result<SecretRow> {
        let (rows, values) = state;
        let generator = d.generator.as_deref().unwrap_or_default();
        let value = SecretValue::new(generate(generator)?);
        let version = next_version(&*secrets.store, ctx.tenant, app, rows, &d.name).await?;
        let sealer = secrets.sealer(ctx.tenant, app).await?;
        let sealed = sealer.seal(&d.name, env, version, value.expose())?;
        let now = crate::now();
        // From the values snapshot that also gives the version the store checks (Kimi
        // re-check of W-4, new finding 2): a concurrent write makes this one conflict.
        let had = values
            .iter()
            .any(|v| v.name == d.name && v.environment == env && v.expires_at.is_none());
        let rotated = rotate && had;
        let previous_until = had.then(|| {
            let overlap = d.overlap_hours.map_or(time::Duration::ZERO, |h| {
                time::Duration::hours(i64::from(h))
            });
            now + overlap.max(PREVIOUS_KEPT)
        });
        let next_rotation_at = d
            .rotate_days
            .map(|days| now + time::Duration::days(i64::from(days)));
        let event = match env {
            Environment::Live => Some(event_data(
                &d.name,
                SecretKind::Generated,
                if rotated { "rotated" } else { "generated" },
            )),
            Environment::Preview => None,
        };
        let mut w = Write::new(
            d.clone(),
            Change::Value {
                environment: env,
                sealed,
                version,
                previous_until,
                rotated,
                next_rotation_at,
            },
            event,
        );
        w.if_due = if_due;
        let row = secrets.store.write(ctx, app, w).await?;
        secrets.evict_redaction(ctx.tenant, app);
        Ok(row)
    }

    /// Makes the current value of a generated secret in `env` when there is none. Another
    /// process that makes it at the same time wins, and its value stays (Kimi review of W-4,
    /// finding 5): every start then reads the one stored value.
    async fn ensure_generated(
        &self,
        ctx: &Context,
        secrets: &AppSecrets,
        app: NodeId,
        d: &Declared,
        env: Environment,
    ) -> Result<()> {
        for _ in 0..WRITE_TRIES {
            let rows = secrets.store.rows(ctx.tenant, app).await?;
            let values = secrets.store.values(ctx.tenant, app).await?;
            let has = values
                .iter()
                .any(|v| v.name == d.name && v.environment == env && v.expires_at.is_none());
            if has {
                return Ok(());
            }
            match self
                .write_generated(ctx, secrets, app, d, (&rows, &values), env, false, None)
                .await
            {
                Ok(_) => return Ok(()),
                Err(e) if is_conflict(&e, "secret_changed") => continue,
                Err(e) => return Err(e),
            }
        }
        Err(version_conflict(&d.name))
    }

    /// The deploy-time rules of a manifest's secrets (see the module docs): kinds that match
    /// the stored rows, and for `env` the generated values made when missing. For `live` (a
    /// publish) every entered secret must have a value (`409`, hint `secret_missing`).
    /// Nothing to do without secrets in the manifest.
    pub(crate) async fn prepare_secrets(
        &self,
        ctx: &Context,
        app: NodeId,
        manifest: &Value,
        env: Environment,
    ) -> Result<()> {
        let decl = declared(manifest);
        if decl.is_empty() {
            return Ok(());
        }
        refuse_unbuilt(manifest)?;
        let secrets = self.secrets_on()?;
        let rows = secrets.store.rows(ctx.tenant, app).await?;
        let values = secrets.store.values(ctx.tenant, app).await?;
        // A stored row of another kind is a conflict only while it holds a value; a row
        // without one takes the declared kind at its next write (review of W-4, finding 2).
        for d in &decl {
            if let Some(r) = rows.iter().find(|r| r.name == d.name)
                && r.kind != d.kind
                && holds_value(r, &values)
            {
                return Err(kind_conflict(&d.name, r.kind));
            }
        }
        if env == Environment::Live {
            self.check_live_secrets(ctx.tenant, app, manifest).await?;
        }
        // A new preview first drops the rows that nothing declares any more (the names of
        // previews that failed, were superseded or expired), so they never hold the places of
        // MAX_SECRET_NAMES for good (Kimi re-check r1 of W-4, third round, finding 1). A failure
        // here leaves them for the next try.
        if env == Environment::Preview
            && let Err(e) = self.drop_unused_secrets(ctx.tenant, app, &decl).await
        {
            tracing::warn!(target: "ruum::apps", tenant = %ctx.tenant, app = %app, error = %e, "unused app secrets could not be dropped");
        }
        // A live value made before the switch is made with the declaration of the release that
        // is live now when it declares the secret as generated too: if this publish fails, the
        // live release starts with a value of its own generator and options. The new options
        // apply under the live switch ([`Self::follow_live_secrets`]; Kimi re-check r1 of W-4,
        // finding 2).
        let live = match env {
            Environment::Live => self.declared_live(ctx.tenant, app).await?,
            Environment::Preview => BTreeMap::new(),
        };
        for d in decl.iter().filter(|d| d.kind == SecretKind::Generated) {
            let d = match live.get(&d.name) {
                Some(l) if l.kind == SecretKind::Generated => l,
                _ => d,
            };
            self.ensure_generated(ctx, &secrets, app, d, env).await?;
        }
        Ok(())
    }

    /// Drops the stored secrets of `app` that hold no live value and that neither the live
    /// manifest, any open preview nor `keep` declares ([`Change::Prune`], the app as actor, no
    /// journal entry). Called by the sweeper after previews of the app expired, by a new
    /// preview, and by `setAppSecret` of a new name at the limit (Kimi re-check r1 of W-4,
    /// finding 3; third round, finding 1). A preview whose deployment is being made while this
    /// runs may lose a preview value it read: the prune raises the app's revision, so its
    /// instances restart and all get the value made again (second round, findings 1 and 2). The
    /// count.
    pub(crate) async fn drop_unused_secrets(
        &self,
        tenant: TenantId,
        app: NodeId,
        keep: &[Declared],
    ) -> Result<usize> {
        let Some(secrets) = self.secrets() else {
            return Ok(0);
        };
        let mut declared = self.declared_by_app(tenant, app).await?;
        for d in keep {
            declared.insert(d.name.clone(), d.clone());
        }
        let rows = secrets.store.rows(tenant, app).await?;
        let ctx = super::bindings::app_ctx(tenant, app);
        let mut n = 0;
        for r in rows
            .iter()
            .filter(|r| r.version.is_none() && !declared.contains_key(&r.name))
        {
            let d = Declared {
                name: r.name.clone(),
                kind: r.kind,
                generator: r.generator.clone(),
                rotate_days: r.rotate_days,
                overlap_hours: r.overlap_hours,
            };
            secrets
                .store
                .write(&ctx, app, Write::new(d, Change::Prune, None))
                .await?;
            n += 1;
        }
        Ok(n)
    }

    /// Every generated secret that already has a live value follows the options of `manifest`
    /// (no value changes). Called by a release under its live switch before it switches
    /// (`stop` false), and with `stop` true once `manifest` is the live one: after the switch,
    /// and with the old live manifest when the release failed (second review of W-4, A; Kimi
    /// re-check r1 of W-4, rounds 4 and 5). Only `stop` ends a schedule that `manifest` no
    /// longer asks for: before the switch it stays, so a failed release that cannot put the
    /// old options back never leaves the live secret unscheduled (the sweeper reads the live
    /// manifest when it is due).
    pub(crate) async fn follow_live_secrets(
        &self,
        ctx: &Context,
        app: NodeId,
        manifest: &Value,
        stop: bool,
    ) -> Result<()> {
        let decl = declared(manifest);
        let Some(secrets) = self.secrets() else {
            return Ok(());
        };
        for d in decl.iter().filter(|d| d.kind == SecretKind::Generated) {
            self.follow_live_declaration(ctx, &secrets, app, d, stop)
                .await?;
        }
        Ok(())
    }

    /// A generated secret that already has a live value follows the live manifest's options
    /// (review of W-4, finding 3): a new, changed or removed generator, `rotate` or `overlap`
    /// updates the row and its next rotation, never the value. A changed generator is used by
    /// the next rotation (`rotateAppSecret` or the schedule): a new value at the publish would
    /// restart the live instances with it (second review of W-4, A).
    async fn follow_live_declaration(
        &self,
        ctx: &Context,
        secrets: &AppSecrets,
        app: NodeId,
        d: &Declared,
        stop: bool,
    ) -> Result<()> {
        let rows = secrets.store.rows(ctx.tenant, app).await?;
        let Some(row) = rows.iter().find(|r| r.name == d.name) else {
            return Ok(());
        };
        if row.kind != d.kind || row.version.is_none() {
            return Ok(());
        }
        let changed = row.generator != d.generator
            || row.rotate_days != d.rotate_days
            || row.overlap_hours != d.overlap_hours
            || (d.rotate_days.is_some() && row.next_rotation_at.is_none());
        let mut scheduled = row.next_rotation_at.is_some();
        if changed {
            // Under the row lock the store applies the declaration to the row as it is then.
            scheduled = secrets
                .store
                .write(ctx, app, Write::new(d.clone(), Change::Options, None))
                .await?
                .next_rotation_at
                .is_some();
        }
        if stop && d.rotate_days.is_none() && scheduled {
            secrets
                .store
                .write(ctx, app, Write::new(d.clone(), Change::Unschedule, None))
                .await?;
        }
        Ok(())
    }

    /// Every entered secret of the manifest has a live value (`409 conflict`, hint
    /// `secret_missing`, the first missing name in `error.details.secret`).
    pub(crate) async fn check_live_secrets(
        &self,
        tenant: TenantId,
        app: NodeId,
        manifest: &Value,
    ) -> Result<()> {
        let decl = declared(manifest);
        if decl.is_empty() {
            return Ok(());
        }
        let secrets = self.secrets_on()?;
        let rows = secrets.store.rows(tenant, app).await?;
        for d in decl.iter().filter(|d| d.kind == SecretKind::Entered) {
            let set = rows
                .iter()
                .any(|r| r.name == d.name && r.kind == SecretKind::Entered && r.version.is_some());
            if !set {
                return Err(Error::Api(
                    ApiError::new(
                        ErrorCode::Conflict,
                        format!(
                            "the secret {} has no value: a person with manage enters it in the app's settings",
                            d.name
                        ),
                    )
                    .with_hint("secret_missing")
                    .with_details(json!({ "secret": d.name })),
                ));
            }
        }
        Ok(())
    }

    /// The secret values a sandbox of `app` in `env` gets at start, for `manifest` (see the
    /// module docs). A generated value that is missing is made (the app is the actor). Values
    /// that do not open fail the start (a message without a value).
    pub async fn secret_env_for_start(
        &self,
        tenant: TenantId,
        app: NodeId,
        manifest: &Value,
        env: crate::runtime::Environment,
    ) -> Result<StartSecrets> {
        let mut out = StartSecrets {
            env: Vec::new(),
            previous: Vec::new(),
        };
        let decl = declared(manifest);
        if decl.is_empty() {
            return Ok(out);
        }
        let secrets = self.secrets_on()?;
        let record_env = match env {
            crate::runtime::Environment::Live => Environment::Live,
            crate::runtime::Environment::Preview => Environment::Preview,
        };
        // Generated values that are missing (a deployment seeded before W-4, or a preview value
        // never made) are made now, with the app as the actor. The values are then read again;
        // when a declared generated value is gone by then (a deleteAppSecret in between), the
        // two steps run again, and a start never goes ahead without it (Kimi review of W-4,
        // finding 2).
        let mut snapshot = None;
        for _ in 0..WRITE_TRIES {
            let rows = secrets.store.rows(tenant, app).await?;
            let wanted: Vec<&Declared> = decl
                .iter()
                .filter(|d| d.kind == SecretKind::Generated)
                .filter(|d| random_bytes_of(d.generator.as_deref().unwrap_or_default()).is_some())
                .filter(|d| !rows.iter().any(|r| r.name == d.name && r.kind != d.kind))
                .collect();
            for d in &wanted {
                let ctx = super::bindings::app_ctx(tenant, app);
                self.ensure_generated(&ctx, &secrets, app, d, record_env)
                    .await?;
            }
            let rows = secrets.store.rows(tenant, app).await?;
            let values = secrets.store.values(tenant, app).await?;
            let complete = wanted.iter().all(|d| {
                rows.iter().any(|r| r.name == d.name && r.kind == d.kind)
                    && values.iter().any(|v| {
                        v.name == d.name && v.environment == record_env && v.expires_at.is_none()
                    })
            });
            if complete {
                snapshot = Some((rows, values));
                break;
            }
        }
        let Some((rows, values)) = snapshot else {
            return Err(Error::Api(
                ApiError::new(
                    ErrorCode::Conflict,
                    "a generated secret of the app changed while the app started",
                )
                .with_hint("secret_changed"),
            ));
        };
        let sealer = secrets.sealer(tenant, app).await?;
        let now = crate::now();
        for d in &decl {
            let Some(row) = rows.iter().find(|r| r.name == d.name) else {
                continue;
            };
            if row.kind != d.kind {
                continue;
            }
            // Where the value comes from: a generated secret's own environment; an entered
            // secret always from live, and in a preview only with the preview flag.
            let source = match (d.kind, record_env) {
                (SecretKind::Generated, e) => Some(e),
                (SecretKind::Entered, Environment::Live) => Some(Environment::Live),
                (SecretKind::Entered, Environment::Preview) => {
                    row.preview.then_some(Environment::Live)
                }
            };
            let Some(source) = source else {
                continue;
            };
            let mut mine: Vec<&SealedValue> = values
                .iter()
                .filter(|v| v.name == d.name && v.environment == source)
                .filter(|v| v.expires_at.is_none_or(|t| t > now))
                .collect();
            mine.sort_by_key(|v| std::cmp::Reverse(v.version));
            for v in mine {
                let value = sealer.open(v)?;
                if v.expires_at.is_none() {
                    // The current live value is the one the row records (Kimi review of W-4,
                    // finding 1: a row moved between current and previous does not pass).
                    if source == Environment::Live && row.version != Some(v.version) {
                        return Err(Error::Internal(format!(
                            "app secret: the current value of {} is not the recorded version",
                            d.name
                        )));
                    }
                    out.env.push(EnvVar::secret(d.name.clone(), value));
                    continue;
                }
                // A previous value: given while the overlap of a generated secret runs (live
                // rotations only), redacted always.
                let overlap_runs = d.kind == SecretKind::Generated
                    && source == Environment::Live
                    && match (d.overlap_hours, row.rotated_at) {
                        (Some(h), Some(at)) => at + time::Duration::hours(i64::from(h)) > now,
                        _ => false,
                    };
                if overlap_runs {
                    out.env.push(EnvVar::secret(
                        format!("RUUM_SECRET_{}_PREVIOUS", d.name),
                        value,
                    ));
                } else {
                    out.previous.push(value);
                }
            }
        }
        Ok(out)
    }

    /// The secret revision of `app` (the sandbox sweep restarts instances made with another).
    /// `0` without secrets.
    pub async fn secrets_revision(&self, tenant: TenantId, app: NodeId) -> Result<i64> {
        match self.secrets() {
            Some(s) => s.store.revision(tenant, app).await,
            None => Ok(0),
        }
    }

    /// [`Self::secrets_revision`] for the sandbox directory
    /// ([`super::sandboxes::SandboxDirectory::with_secret_changes`]). `None` on a store error
    /// (the sweep decides nothing then and asks again).
    pub fn secret_changes(self: &Arc<Self>) -> super::sandboxes::SecretChanges {
        let me = self.clone();
        Arc::new(move |tenant, app| {
            let me = me.clone();
            Box::pin(async move {
                match me.secrets_revision(tenant, app).await {
                    Ok(r) => Some(r),
                    Err(e) => {
                        tracing::warn!(target: "ruum::apps", %tenant, error = %e, "the secret revision of an app could not be read");
                        None
                    }
                }
            })
        })
    }

    /// Rotates every generated secret whose `rotate` is due (the app is the actor). The count.
    /// Each rotation claims its schedule (`if_due`), so of several server processes only one
    /// rotates a secret (Kimi review of W-4, finding 3). A secret that the live manifest no
    /// longer names as generated with `rotate` stops rotating (finding 6). A secret that fails
    /// goes to the log and its next try moves [`ROTATION_RETRY`] forward; the round goes on with
    /// the next one, so one stuck secret never stops the rotations of other apps or tenants
    /// (review of W-4, finding 4).
    pub async fn rotate_due_secrets(&self) -> Result<usize> {
        let Some(secrets) = self.secrets() else {
            return Ok(0);
        };
        let due = secrets.store.due(crate::now(), DUE_BATCH).await?;
        let mut n = 0;
        for (tenant, app, name, at) in due {
            match self.rotate_one_due(&secrets, tenant, app, &name, at).await {
                Ok(true) => n += 1,
                Ok(false) => {}
                Err(e) => {
                    tracing::warn!(target: "ruum::apps", %tenant, app = %app, secret = %name, error = %e, "a scheduled rotation failed; it is tried again later");
                    let ctx = super::bindings::app_ctx(tenant, app);
                    let d = Declared {
                        name: name.clone(),
                        kind: SecretKind::Generated,
                        generator: None,
                        rotate_days: None,
                        overlap_hours: None,
                    };
                    let mut w =
                        Write::new(d, Change::Postpone(crate::now() + ROTATION_RETRY), None);
                    w.if_due = Some(at);
                    if let Err(e) = secrets.store.write(&ctx, app, w).await
                        && !is_conflict(&e, "rotation_taken")
                    {
                        tracing::warn!(target: "ruum::apps", %tenant, app = %app, secret = %name, error = %e, "a failed rotation could not be moved to a later time");
                    }
                }
            }
        }
        Ok(n)
    }

    /// One due rotation of [`Self::rotate_due_secrets`]: `true` when it rotated.
    async fn rotate_one_due(
        &self,
        secrets: &AppSecrets,
        tenant: TenantId,
        app: NodeId,
        name: &str,
        at: OffsetDateTime,
    ) -> Result<bool> {
        let ctx = super::bindings::app_ctx(tenant, app);
        // Under the live switch, as `rotateAppSecret` (Kimi re-check r1 of W-4, second round,
        // finding 3). A busy switch is an error: the item backs off and is tried again later.
        let _switch = self.lock_live_switch(tenant, app).await?;
        let live = self.declared_live(tenant, app).await?;
        let rows = secrets.store.rows(tenant, app).await?;
        let values = secrets.store.values(tenant, app).await?;
        let Some(row) = rows.iter().find(|r| r.name == name) else {
            return Ok(false);
        };
        let d = match live.get(name) {
            Some(d) if d.kind == SecretKind::Generated && d.rotate_days.is_some() => d.clone(),
            _ => {
                // Not rotating any more: the schedule goes.
                let d = Declared {
                    name: row.name.clone(),
                    kind: row.kind,
                    generator: row.generator.clone(),
                    rotate_days: None,
                    overlap_hours: row.overlap_hours,
                };
                let mut w = Write::new(d, Change::Unschedule, None);
                w.if_due = Some(at);
                return match secrets.store.write(&ctx, app, w).await {
                    Ok(_) => Ok(false),
                    Err(e) if is_conflict(&e, "rotation_taken") => Ok(false),
                    Err(e) => Err(e),
                };
            }
        };
        match self
            .write_generated(
                &ctx,
                secrets,
                app,
                &d,
                (&rows, &values),
                Environment::Live,
                true,
                Some(at),
            )
            .await
        {
            Ok(_) => Ok(true),
            // Another process rotated it first, or a write came in between: the next round
            // sees the new schedule.
            Err(e) if is_conflict(&e, "rotation_taken") || is_conflict(&e, "secret_changed") => {
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }
}
