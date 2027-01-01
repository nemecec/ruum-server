//! Telemetry of apps: the record model, the privacy pipeline and the store border (design 8.5
//! and 9.6, `docs/STEP3.md` "Telemetry and privacy"; decision 0006 answer 4: the pipeline is
//! Rust code, not Collector processors).
//!
//! # The border
//!
//! - [`TelemetryIngest`]: takes a [`Batch`] of one source ([`SourceIdentity`]) and runs the
//!   pipeline. [`PipelineIngest`] is the one implementation; it works with any store.
//! - [`TelemetryStore`]: holds classified records, one storage tenant per Ruum tenant, and reads
//!   them back by a typed [`TelemetryFilter`]. [`memory::MemoryTelemetryStore`] here; card O-1b
//!   adds the real store (Loki, Mimir, Tempo).
//! - [`FieldClassSource`]: the classes of the fields of one app. [`memory::MemoryFieldClasses`]
//!   here; card O-2 adds the Postgres one over `telemetry_fields` (`classes.rs`).
//! - [`SecretSource`]: the app's current and previous secret values and the workload token.
//!   [`memory::MemorySecretSource`] here; card O-1b decides where the real values come from.
//!
//! # The identity of a record
//!
//! The tenant, app, deployment and environment of a record come only from the
//! [`SourceIdentity`] that the caller gives (the authenticated source). The pipeline drops every
//! attribute in the reserved namespace `ruum.*` that a record carries and writes
//! `ruum.tenant`, `ruum.app`, `ruum.deployment` and `ruum.environment` itself. The storage
//! tenant is `identity.tenant`, never a value of a record.
//!
//! # The pipeline
//!
//! [`classify::process`] is a plain function of the batch, the classes, the key and the secret
//! matcher, so every store gets the same treatment. The order (review R6):
//!
//! 1. secrets ([`secrets::SecretMatcher`]),
//! 2. the deny-list ([`denylist`]),
//! 3. the classes ([`classify::effective_class`]),
//! 4. the free-text patterns ([`scrub`]),
//! 5. pseudonyms with the per-app key ([`app_telemetry_key`]; a preview has its own key,
//!    [`source_telemetry_key`]),
//! 6. optional encrypted personal fields for a gateway-authenticated visit.
//!
//! The input types have no `Debug`, error texts name
//! no value, and the pipeline writes no `tracing` events.

mod browser;
pub mod classes;
pub mod classify;
pub mod conformance;
pub mod denylist;
pub mod erasure;
pub mod errors;
pub(crate) mod issue_reveal;
pub(crate) use issue_reveal::path_name;
pub mod lgtm;
pub mod memory;
pub mod otlp;
pub mod processor;
pub mod query;
pub mod raw_copy;
pub mod retention;
pub mod scrub;
pub mod secrets;
pub mod source;

#[cfg(test)]
mod tests;

use crate::Result;
use crate::ids::{NodeId, TenantId};
use crate::privacy::keys::TenantKeys;
use crate::privacy::{
    HiddenValue, HmacPseudonymizer, Pseudonym, PseudonymKey, Pseudonymizer, SqlValue,
};
use crate::runtime::{Environment, SecretValue, WorkloadIdentity};
use crate::usage::{Charged, HeldUsage, Meter, UsageEvent, UsageSink};
use async_trait::async_trait;
use serde::{Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use time::OffsetDateTime;
use uuid::Uuid;

// ---------------------------------------------------------------------------- identity

/// Who sent a batch: the authenticated source (card O-1b authenticates it). Never read from a
/// record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct SourceIdentity {
    pub tenant: TenantId,
    /// The app node.
    pub app: NodeId,
    /// The deployment (`app_deployments.id`).
    pub deployment: Uuid,
    pub environment: Environment,
}

impl From<&WorkloadIdentity> for SourceIdentity {
    fn from(w: &WorkloadIdentity) -> Self {
        SourceIdentity {
            tenant: w.tenant,
            app: w.app,
            deployment: w.deployment,
            environment: w.environment,
        }
    }
}

/// The reserved attribute namespace. The pipeline drops these attributes from records and
/// writes the identity attributes itself.
pub const RESERVED_PREFIX: &str = "ruum.";

/// The identity attributes that the pipeline writes on every record.
pub const ATTR_TENANT: &str = "ruum.tenant";
pub const ATTR_APP: &str = "ruum.app";
pub const ATTR_DEPLOYMENT: &str = "ruum.deployment";
pub const ATTR_ENVIRONMENT: &str = "ruum.environment";
/// The origin of a record (`backend`, `frontend`, `platform`; card G-2).
pub const ATTR_ORIGIN: &str = "ruum.origin";
/// The authenticated source of a record (`browser` for the app gateway; card G-2).
pub const ATTR_SOURCE: &str = "ruum.source";
/// Whether a record may count toward automatic rollback (`false` for browser events; decision
/// 0006-17, card W-3c).
pub const ATTR_ROLLBACK_SIGNAL: &str = "ruum.rollback_signal";
/// The ID of the page that sent a browser record (the gateway's hash of the page's code; cards
/// G-2 and CONSENT-1). No cookie carries it, and it ends with the page.
pub const ATTR_VISIT: &str = "ruum.visit";
/// The gateway-verified pairwise user subject (from the session, or `anonymous:` with the
/// ID of [`ATTR_VISIT`]; card G-2).
pub const ATTR_USER: &str = "ruum.user";
/// The browser event kind (`error`, `unhandled_rejection`, `console_error`, `failed_request`,
/// `breadcrumb`; card G-2).
pub const ATTR_BROWSER_KIND: &str = "ruum.browser.kind";
/// The calling actor of an app-to-app API call (`app:<principal>`; card B-3b + G-3).
pub const ATTR_ACTOR: &str = "ruum.actor";
/// The calling app node ID of an app-to-app API call (card B-3b + G-3).
pub const ATTR_CALLER_APP: &str = "ruum.caller_app";
/// The called API name of an app-to-app API call (card B-3b + G-3).
pub const ATTR_API: &str = "ruum.api";
/// The granted scopes of an app-to-app API call, comma-separated (card B-3b + G-3).
pub const ATTR_SCOPES: &str = "ruum.scopes";
/// That an app-to-app API call acted for a person ([`ON_BEHALF_OF_PERSON`]; card B-3b + G-3).
/// Never who: the audit record of the hop names the person, and a pairwise subject here would
/// tell whoever reads both which subject is which person (card PRIV-1, finding PV-7). Rows of
/// earlier releases hold the subject; no read answer shows it (`query::log_view`).
pub const ATTR_ON_BEHALF_OF: &str = "ruum.on_behalf_of";
/// The one value of [`ATTR_ON_BEHALF_OF`].
pub const ON_BEHALF_OF_PERSON: &str = "person";
/// The delegation chain of apps, comma-separated (card B-3b + G-3).
pub const ATTR_CHAIN: &str = "ruum.chain";
/// The final HTTP status of an app-to-app call through the internal gateway (card G-3c): the
/// called app's, or the gateway's own `502`/`504`.
pub const ATTR_STATUS: &str = "ruum.status";
/// The call ID of an app-to-app call through the internal gateway (card G-3d): the `jti` of
/// the call's ticket, also `data.call` of the hop's audit record, so the two link. The link is
/// for operators, who read the store: no read answer for people with `edit` on the app shows it
/// (card PRIV-1, finding PV-7).
pub const ATTR_CALL: &str = "ruum.call";

/// The scheduled job of a run's record (card R-5, `apps::jobs`).
pub const ATTR_JOB: &str = "ruum.job";
/// The run ID of a job's record; none for a due time without a run.
pub const ATTR_RUN: &str = "ruum.run";
/// The due time of a job's record (RFC 3339, UTC).
pub const ATTR_DUE: &str = "ruum.due";
/// The event of a delivery's record, and of the record of a publish (card R-6c, `apps::events`).
pub const ATTR_EVENT: &str = "ruum.event";
/// The exact topic of the event.
pub const ATTR_TOPIC: &str = "ruum.topic";
/// The binding of the receiving app that the event came through.
pub const ATTR_BINDING: &str = "ruum.binding";
/// The number of the try of a delivery, from 1.
pub const ATTR_ATTEMPT: &str = "ruum.attempt";
/// How many subscriptions an accepted event goes to; never whose.
pub const ATTR_SUBSCRIBERS: &str = "ruum.subscribers";
/// How a due time of a job ended (`apps::jobs::store::JobRecord::outcome`), or a delivery of an event
/// (`apps::events::delivery`).
pub const ATTR_OUTCOME: &str = "ruum.outcome";
/// Why a due time of a job was skipped or did not start.
pub const ATTR_REASON: &str = "ruum.reason";
/// How long the run of a job took, in milliseconds.
pub const ATTR_DURATION_MS: &str = "ruum.duration_ms";

// ---------------------------------------------------------------------------- classes

/// The kind of a telemetry field (`telemetry_field_kind`). The same name with another kind is
/// another field with its own class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    /// A field of a log message template, or an attribute of a log record.
    LogField,
    /// A label of a metric point.
    MetricLabel,
    /// An attribute of a span, of a span event or of a span link.
    SpanAttribute,
}

impl FieldKind {
    pub fn as_str(self) -> &'static str {
        match self {
            FieldKind::LogField => "log_field",
            FieldKind::MetricLabel => "metric_label",
            FieldKind::SpanAttribute => "span_attribute",
        }
    }

    fn index(self) -> usize {
        match self {
            FieldKind::LogField => 0,
            FieldKind::MetricLabel => 1,
            FieldKind::SpanAttribute => 2,
        }
    }
}

/// The class of a field (design 8.5, `data_class`). The order is the strictness:
/// `Normal < Personal < Secret`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldClass {
    Normal,
    Personal,
    Secret,
}

/// One row of `telemetry_fields`: the class, whether a person confirmed it, and the suggestion
/// of the privacy file or the review agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldClassEntry {
    pub class: FieldClass,
    /// `confirmed_at` is set.
    pub confirmed: bool,
    pub suggested: Option<FieldClass>,
}

impl FieldClassEntry {
    /// A class that a person confirmed, without a suggestion.
    pub fn confirmed(class: FieldClass) -> Self {
        FieldClassEntry {
            class,
            confirmed: true,
            suggested: None,
        }
    }

    /// A listed field that no person confirmed.
    pub fn unconfirmed(class: FieldClass) -> Self {
        FieldClassEntry {
            class,
            confirmed: false,
            suggested: None,
        }
    }

    pub fn with_suggestion(mut self, suggested: FieldClass) -> Self {
        self.suggested = Some(suggested);
        self
    }
}

/// The classes of the fields of one app.
#[derive(Clone, Debug, Default)]
pub struct FieldClasses {
    fields: HashMap<String, [Option<FieldClassEntry>; 3]>,
}

impl FieldClasses {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, kind: FieldKind, name: impl Into<String>, entry: FieldClassEntry) {
        self.fields.entry(name.into()).or_default()[kind.index()] = Some(entry);
    }

    pub fn get(&self, kind: FieldKind, name: &str) -> Option<FieldClassEntry> {
        self.fields.get(name).and_then(|k| k[kind.index()])
    }

    pub fn len(&self) -> usize {
        self.fields
            .values()
            .map(|k| k.iter().flatten().count())
            .sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Where the pipeline reads the classes of an app's fields, once per batch. The Postgres
/// implementation over `telemetry_fields` is card O-2's (`classes.rs`); wrap it in
/// [`classify::CachedFieldClasses`] for a short cache.
#[async_trait]
pub trait FieldClassSource: Send + Sync {
    async fn classes(&self, tenant: TenantId, app: NodeId) -> Result<Arc<FieldClasses>>;
}

/// Where the pipeline reads the secret values to redact: the app's current and previous secret
/// values and the workload token of the source.
#[async_trait]
pub trait SecretSource: Send + Sync {
    async fn secrets(&self, identity: &SourceIdentity) -> Result<Vec<SecretValue>>;
}

// ---------------------------------------------------------------------------- input records

/// A value of a field, an attribute or a label as the source sent it. It has no `Debug`, so a
/// raw value never ends up in a log by accident.
#[derive(Clone, PartialEq, Serialize, serde::Deserialize)]
pub enum AttrValue {
    Str(String),
    Int(i64),
    Float(#[serde(with = "raw_copy::float_bits")] f64),
    Bool(bool),
}

impl AttrValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            AttrValue::Str(s) => Some(s),
            _ => None,
        }
    }

    /// The bytes that the batch size cap counts.
    fn size(&self) -> usize {
        match self {
            AttrValue::Str(s) => s.len(),
            _ => 8,
        }
    }
}

impl From<&str> for AttrValue {
    fn from(s: &str) -> Self {
        AttrValue::Str(s.to_owned())
    }
}

impl From<String> for AttrValue {
    fn from(s: String) -> Self {
        AttrValue::Str(s)
    }
}

impl From<i64> for AttrValue {
    fn from(v: i64) -> Self {
        AttrValue::Int(v)
    }
}

impl From<f64> for AttrValue {
    fn from(v: f64) -> Self {
        AttrValue::Float(v)
    }
}

impl From<bool> for AttrValue {
    fn from(v: bool) -> Self {
        AttrValue::Bool(v)
    }
}

/// A named value of a record.
#[derive(Clone, PartialEq)]
pub struct Attribute {
    pub key: String,
    pub value: AttrValue,
}

impl Attribute {
    pub fn new(key: impl Into<String>, value: impl Into<AttrValue>) -> Self {
        Attribute {
            key: key.into(),
            value: value.into(),
        }
    }
}

/// The severity of a log record (OTel severity ranges).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Fatal,
}

/// The body of a log record.
#[derive(Clone, PartialEq)]
pub enum LogBody {
    /// A message template (`order {order_id} paid by {customer}`) and its named fields.
    Template {
        template: String,
        fields: Vec<Attribute>,
    },
    /// Free text without a template: `personal`, scrubbed with patterns.
    Text(String),
}

/// One log record.
#[derive(Clone, PartialEq)]
pub struct LogRecord {
    pub time: OffsetDateTime,
    pub severity: Severity,
    pub body: LogBody,
    pub attributes: Vec<Attribute>,
}

/// The kind of a metric point.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MetricKind {
    Counter,
    Gauge,
    Histogram,
}

/// One metric point.
#[derive(Clone, PartialEq)]
pub struct MetricPoint {
    pub time: OffsetDateTime,
    pub name: String,
    pub kind: MetricKind,
    pub value: f64,
    pub labels: Vec<Attribute>,
}

/// The kind of a span (OTel `SpanKind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpanKind {
    Internal,
    Server,
    Client,
    Producer,
    Consumer,
}

/// The status code of a span.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusCode {
    Unset,
    Ok,
    Error,
}

/// An event of a span (an exception, a log point).
#[derive(Clone, PartialEq)]
pub struct SpanEvent {
    pub time: OffsetDateTime,
    /// Free text: scrubbed with patterns.
    pub name: String,
    pub attributes: Vec<Attribute>,
}

/// A link of a span to another span.
#[derive(Clone, PartialEq)]
pub struct SpanLink {
    /// 32 lowercase hex characters.
    pub trace_id: String,
    /// 16 lowercase hex characters.
    pub span_id: String,
    pub attributes: Vec<Attribute>,
}

/// One span.
#[derive(Clone, PartialEq)]
pub struct Span {
    /// 32 lowercase hex characters, not all zero.
    pub trace_id: String,
    /// 16 lowercase hex characters, not all zero.
    pub span_id: String,
    pub parent_span_id: Option<String>,
    /// Scrubbed with patterns (`GET /users/alice@example.com` happens).
    pub name: String,
    pub kind: SpanKind,
    pub start: OffsetDateTime,
    pub end: OffsetDateTime,
    pub status: StatusCode,
    /// Free text (an exception message): scrubbed with patterns.
    pub status_message: Option<String>,
    pub attributes: Vec<Attribute>,
    pub events: Vec<SpanEvent>,
    pub links: Vec<SpanLink>,
}

/// One batch of one source. OTLP-shaped, not OTLP-bound: card O-1b maps OTLP onto it.
#[derive(Clone, Default, PartialEq)]
pub struct Batch {
    pub logs: Vec<LogRecord>,
    pub metrics: Vec<MetricPoint>,
    pub spans: Vec<Span>,
}

impl Batch {
    pub fn records(&self) -> usize {
        self.logs.len() + self.metrics.len() + self.spans.len()
    }
}

// ---------------------------------------------------------------------------- stored records

/// A value after the pipeline (`TelemetryValue` of `contracts/openapi.yaml`): a `normal` value,
/// the hidden-value marker or a pseudonym marker.
#[derive(Clone, Debug, PartialEq)]
pub enum StoredValue {
    Text(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Hidden(HiddenValue),
    Pseudonym(Pseudonym),
}

impl StoredValue {
    /// The text that a field equality filter compares with: the text, the number, the pseudonym
    /// ID. The hidden-value marker never matches.
    pub fn match_text(&self) -> Option<String> {
        match self {
            StoredValue::Text(s) => Some(s.clone()),
            StoredValue::Int(i) => Some(i.to_string()),
            StoredValue::Float(f) => Some(f.to_string()),
            StoredValue::Bool(b) => Some(b.to_string()),
            StoredValue::Pseudonym(p) => Some(p.id().to_owned()),
            StoredValue::Hidden(_) => None,
        }
    }

    pub fn is_hidden_secret(&self) -> bool {
        matches!(self, StoredValue::Hidden(h) if *h == HiddenValue::SECRET)
    }

    pub fn as_pseudonym(&self) -> Option<&Pseudonym> {
        match self {
            StoredValue::Pseudonym(p) => Some(p),
            _ => None,
        }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            StoredValue::Text(s) => Some(s),
            _ => None,
        }
    }
}

impl Serialize for StoredValue {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            StoredValue::Text(v) => s.serialize_str(v),
            StoredValue::Int(v) => s.serialize_i64(*v),
            StoredValue::Float(v) => s.serialize_f64(*v),
            StoredValue::Bool(v) => s.serialize_bool(*v),
            StoredValue::Hidden(v) => v.serialize(s),
            StoredValue::Pseudonym(v) => v.serialize(s),
        }
    }
}

/// A named value after the pipeline.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StoredAttribute {
    pub key: String,
    pub value: StoredValue,
}

impl StoredAttribute {
    pub fn text(key: &str, value: impl Into<String>) -> Self {
        StoredAttribute {
            key: key.to_owned(),
            value: StoredValue::Text(value.into()),
        }
    }
}

/// The value of the first attribute named `key`.
pub fn attr<'a>(attrs: &'a [StoredAttribute], key: &str) -> Option<&'a StoredValue> {
    attrs.iter().find(|a| a.key == key).map(|a| &a.value)
}

/// A log record after the pipeline.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StoredLog {
    pub source: SourceIdentity,
    #[serde(with = "time::serde::rfc3339")]
    pub time: OffsetDateTime,
    pub severity: Severity,
    /// The template (scrubbed with patterns); `None` for free text.
    pub template: Option<String>,
    /// The free text after the scrubber; `None` for a template.
    pub text: Option<String>,
    pub fields: Vec<StoredAttribute>,
    /// The record's attributes, then the identity attributes.
    pub attributes: Vec<StoredAttribute>,
}

/// A metric point after the pipeline. Every label is `normal`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StoredMetric {
    pub source: SourceIdentity,
    #[serde(with = "time::serde::rfc3339")]
    pub time: OffsetDateTime,
    pub name: String,
    pub kind: MetricKind,
    pub value: f64,
    /// The record's `normal` labels, then the identity labels.
    pub labels: Vec<StoredAttribute>,
}

/// A span event after the pipeline.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StoredEvent {
    #[serde(with = "time::serde::rfc3339")]
    pub time: OffsetDateTime,
    pub name: String,
    pub attributes: Vec<StoredAttribute>,
}

/// A span link after the pipeline.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StoredLink {
    pub trace_id: String,
    pub span_id: String,
    pub attributes: Vec<StoredAttribute>,
}

/// A span after the pipeline.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StoredSpan {
    pub source: SourceIdentity,
    pub trace_id: String,
    pub span_id: String,
    pub parent_span_id: Option<String>,
    pub name: String,
    pub kind: SpanKind,
    #[serde(with = "time::serde::rfc3339")]
    pub start: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub end: OffsetDateTime,
    pub status: StatusCode,
    pub status_message: Option<String>,
    /// The span's attributes, then the identity attributes.
    pub attributes: Vec<StoredAttribute>,
    pub events: Vec<StoredEvent>,
    pub links: Vec<StoredLink>,
}

/// Records after the pipeline: what a store writes and what a read returns.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ClassifiedBatch {
    pub logs: Vec<StoredLog>,
    pub metrics: Vec<StoredMetric>,
    pub spans: Vec<StoredSpan>,
}

impl ClassifiedBatch {
    pub fn records(&self) -> usize {
        self.logs.len() + self.metrics.len() + self.spans.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records() == 0
    }

    /// The bytes that the meter counts: the JSON form of the records. Counted as it is
    /// written, so the JSON text is never held in memory (Kimi run 13 finding 1).
    pub fn byte_size(&self) -> usize {
        struct Count(usize);
        impl std::io::Write for Count {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0 += buf.len();
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut n = Count(0);
        serde_json::to_writer(&mut n, self).expect("stored telemetry records serialise to JSON");
        n.0
    }
}

// ---------------------------------------------------------------------------- reads

/// One signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Signal {
    Logs,
    Metrics,
    Traces,
}

/// A field equality: an attribute, template field or label `key` whose value has the text
/// `value` ([`StoredValue::match_text`]: a pseudonym compares by its ID).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldEquals {
    pub key: String,
    pub value: String,
}

/// A typed filter of a read. There is no query string of any store language: card O-2 builds
/// LogQL, PromQL and TraceQL from this filter, escaped. The tenant is not part of the filter:
/// it is the separate argument of [`TelemetryStore::read`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TelemetryFilter {
    pub signal: Option<Signal>,
    pub app: Option<NodeId>,
    pub environment: Option<Environment>,
    pub deployment: Option<Uuid>,
    /// Inclusive.
    pub from: Option<OffsetDateTime>,
    /// Exclusive.
    pub to: Option<OffsetDateTime>,
    /// Logs only: at least this severity.
    pub min_severity: Option<Severity>,
    /// All must match.
    pub fields: Vec<FieldEquals>,
    pub limit: Option<usize>,
    /// Logs only: words that must all be in the record ([`log_has_words`]). Card O-2.
    pub words: Vec<String>,
    /// Logs: the record's [`LOG_TRACE_ID`] attribute; spans: the span's trace ID. Only 32
    /// lower-case hex characters match anything ([`is_trace_id`]). Card O-2.
    pub trace_id: Option<String>,
    /// Logs only: the origin of the record ([`log_origin`]). Card O-2.
    pub origin: Option<LogOrigin>,
    /// Keep the newest `limit` matches instead of the oldest (the answer is still oldest
    /// first). Card O-2 (`searchAppLogs` is newest first).
    pub newest: bool,
}

/// Where a log record comes from (`AppLogRecord.origin`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LogOrigin {
    /// Standard output and the OTel SDK of the app (through the runtime and the processor).
    Backend,
    /// The browser script (card G-2; no such record exists before it).
    Frontend,
    /// Build and deploy events of the platform (no such record exists yet).
    Platform,
}

impl LogOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            LogOrigin::Backend => "backend",
            LogOrigin::Frontend => "frontend",
            LogOrigin::Platform => "platform",
        }
    }
}

/// The origin of a stored log record. Backend records carry no `ruum.origin` attribute; the
/// browser pipeline (card G-2) writes `ruum.origin = "frontend"`, and platform events will
/// write `"platform"`.
pub fn log_origin(r: &StoredLog) -> LogOrigin {
    match attr(&r.attributes, ATTR_ORIGIN).and_then(StoredValue::as_text) {
        Some("frontend") => LogOrigin::Frontend,
        Some("platform") => LogOrigin::Platform,
        _ => LogOrigin::Backend,
    }
}

/// Whether a stored log record came from the authenticated `browser` source (card G-2). Card
/// O-3a uses this to cap new browser fingerprints per app and hour (decision 0006-17).
pub fn is_browser_log(r: &StoredLog) -> bool {
    attr(&r.attributes, ATTR_SOURCE).and_then(StoredValue::as_text) == Some("browser")
}

/// Whether a stored log record may count toward automatic rollback (decision 0006-17, card
/// W-3c): browser events never do.
pub fn counts_for_rollback(r: &StoredLog) -> bool {
    !is_browser_log(r)
        && attr(&r.attributes, ATTR_ROLLBACK_SIGNAL) != Some(&StoredValue::Bool(false))
}

/// The OTLP log's trace ID or the Node SDK's correlation attribute.
pub const LOG_TRACE_ID: &str = "trace_id";

/// Whether `s` is an OTel trace ID in the form of the contract (`^[0-9a-f]{32}$`).
pub fn is_trace_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The trace ID of a stored log record: its [`LOG_TRACE_ID`] attribute when it is readable
/// text of the trace ID form.
pub fn log_trace_id(r: &StoredLog) -> Option<&str> {
    attr(&r.attributes, LOG_TRACE_ID)
        .and_then(StoredValue::as_text)
        .filter(|t| is_trace_id(t))
}

/// Whether every word of `words` is in the record (case-sensitive): in its template or free
/// text, in a readable (`normal`) value of a field or attribute, or equal to the ID of a
/// pseudonym the record holds (`p_...`). A hidden-value marker never matches. The identity
/// attributes (`ruum.*`) are not searched, and neither is a field that no answer shows
/// (`query::is_searched`): a search must not tell what an answer hides.
pub fn log_has_words(r: &StoredLog, words: &[String]) -> bool {
    words.iter().all(|w| {
        r.template
            .as_deref()
            .is_some_and(|t| t.contains(w.as_str()))
            || r.text.as_deref().is_some_and(|t| t.contains(w.as_str()))
            || r.fields
                .iter()
                .filter(|a| query::is_searched(a))
                .chain(
                    r.attributes
                        .iter()
                        .filter(|a| !classify::is_reserved(&a.key)),
                )
                .any(|a| match &a.value {
                    StoredValue::Text(s) => s.contains(w.as_str()),
                    StoredValue::Int(i) => i.to_string() == *w,
                    StoredValue::Float(f) => f.to_string() == *w,
                    StoredValue::Bool(b) => b.to_string() == *w,
                    StoredValue::Pseudonym(p) => p.id() == w,
                    StoredValue::Hidden(_) => false,
                })
    })
}

/// The parts of a log filter that the stores apply alike on the decoded records: the words,
/// the trace ID and the origin.
pub fn log_extra_matches(r: &StoredLog, f: &TelemetryFilter) -> bool {
    log_has_words(r, &f.words)
        && f.trace_id
            .as_deref()
            .is_none_or(|t| is_trace_id(t) && log_trace_id(r) == Some(t))
        && f.origin.is_none_or(|o| log_origin(r) == o)
}

/// The part of a span filter that the stores apply alike: the trace ID.
pub fn span_extra_matches(r: &StoredSpan, f: &TelemetryFilter) -> bool {
    f.trace_id
        .as_deref()
        .is_none_or(|t| is_trace_id(t) && r.trace_id == t)
}

impl TelemetryFilter {
    pub fn app(app: NodeId) -> Self {
        TelemetryFilter {
            app: Some(app),
            ..Default::default()
        }
    }
}

// ---------------------------------------------------------------------------- report

/// Why a record was dropped. A dropped record is never stored in part.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DropReason {
    /// The batch had more records than [`Limits::max_records`].
    TooManyRecords,
    /// The batch was larger than [`Limits::max_batch_bytes`].
    BatchTooLarge,
    /// The record had more values than [`Limits::max_fields`].
    TooManyFields,
    /// A value or a name was longer than [`Limits::max_value_bytes`].
    ValueTooLong,
    /// A trace or span ID is not of the OTel form.
    InvalidId,
    /// A trace or span ID, or a metric name, holds a secret value.
    SecretInIdentifier,
    /// A metric name does not have the OTel instrument name syntax
    /// ([`classify::is_metric_name`]).
    InvalidName,
    /// A metric name holds a match of a free-text pattern (an email, a card number, a token).
    PatternInName,
    /// A metric point value holds a secret value (a secret of digits only).
    SecretInValue,
}

/// What one ingest did. Counts and names only; never a value.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct IngestReport {
    pub stored_logs: u64,
    pub stored_metrics: u64,
    pub stored_spans: u64,
    pub dropped: BTreeMap<DropReason, u64>,
    /// Values and texts in which the secret matcher found a secret.
    pub secrets_redacted: u64,
    /// Values that became a pseudonym (fields, attributes, matches of the free-text patterns).
    pub pseudonymized: u64,
    /// Values that became the hidden-value marker by class or deny-list.
    pub hidden: u64,
    /// Metric labels dropped because their class is not `normal`.
    pub labels_dropped: u64,
    /// `ruum.*` attributes of records that were dropped (the pipeline writes its own).
    pub reserved_dropped: u64,
    /// Attributes whose name is not a valid attribute key, or holds a match of a free-text
    /// pattern (a card number, a token).
    pub invalid_names_dropped: u64,
    /// Fields that the class source does not know ("seen"), so card O-2 can write
    /// `first_seen_at`. Only names of the `telemetry_fields` pattern.
    pub unknown_fields: BTreeSet<(FieldKind, String)>,
    /// The bytes metered ([`ClassifiedBatch::byte_size`]).
    pub bytes: u64,
    /// Records stored without a raw copy because their encrypted envelope was
    /// larger than [`raw_copy::MAX_RAW_ENVELOPE`] (card O-3b).
    pub raw_copies_skipped: u64,
}

impl IngestReport {
    pub fn dropped(&self, reason: DropReason) -> u64 {
        self.dropped.get(&reason).copied().unwrap_or(0)
    }

    pub(crate) fn drop(&mut self, reason: DropReason) {
        *self.dropped.entry(reason).or_default() += 1;
    }
}

// ---------------------------------------------------------------------------- limits

/// The caps of a batch and a record. Over a cap, the record is dropped with a counted reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The records of one batch.
    pub max_records: usize,
    /// The bytes of one batch: strings by length, numbers as 8 bytes, plus a fixed overhead
    /// per value and per record (`classify::VALUE_OVERHEAD`, `classify::RECORD_OVERHEAD`), so
    /// the cap also bounds what the pipeline makes of the batch.
    pub max_batch_bytes: usize,
    /// The values of one record (fields, attributes, labels, events, links and their
    /// attributes).
    pub max_fields: usize,
    /// The bytes of one value, name, message or text. Also the cap of the free-text scrubber.
    pub max_value_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_records: 10_000,
            max_batch_bytes: 8 * 1024 * 1024,
            max_fields: 256,
            max_value_bytes: scrub::MAX_TEXT_BYTES,
        }
    }
}

// ---------------------------------------------------------------------------- traits

/// Runs the pipeline on a batch of one source and writes the result to a store.
#[async_trait]
pub trait TelemetryIngest: Send + Sync {
    async fn ingest(&self, identity: &SourceIdentity, batch: Batch) -> Result<IngestReport>;

    /// Called only with the subject and visit verified by the gateway. A workload
    /// token alone identifies no visitor.
    async fn ingest_visit(
        &self,
        _identity: &SourceIdentity,
        _visit: &raw_copy::Visit,
        _batch: Batch,
    ) -> Result<(IngestReport, Vec<raw_copy::RecordId>)> {
        Err(crate::Error::Internal(
            "Visit ingest is unavailable.".into(),
        ))
    }
}

/// Records dropped by a store's size limits (Loki `MAX_LOG_LINE`, Mimir `MAX_LABEL_VALUE`)
/// before metering and writing (backlog P-98).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WriteSkipped {
    pub logs: u64,
    pub metrics: u64,
    pub raw_copies_stripped: u64,
}

/// The metrics and traces of a tenant that are past its plan's days (backlog T-512).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OldRecords {
    /// Metric points.
    pub metrics: u64,
    /// Traces with a span of that age. A store may stop at its search limit.
    pub traces: u64,
    /// The start of the time that was counted; older records are not in the numbers. `None`: all
    /// were counted.
    pub counted_from: Option<OffsetDateTime>,
}

/// The most traces of one [`TelemetryStore::read_visit_logs`].
pub const MAX_VISIT_TRACES: usize = 64;

/// What [`TelemetryStore::read_visit_logs`] reads.
#[derive(Clone, Debug, PartialEq)]
pub struct VisitLogsQuery {
    pub app: NodeId,
    pub environment: Environment,
    /// Inclusive.
    pub from: OffsetDateTime,
    /// Exclusive.
    pub to: OffsetDateTime,
    /// The visit of the browser records (`ruum.visit`); empty for none.
    pub visit: String,
    /// The traces of the backend records; only the first [`MAX_VISIT_TRACES`] are read.
    pub trace_ids: Vec<String>,
    pub limit: usize,
}

/// One record of a visit without its private attributes, and the ID of its raw copy
/// (`ruum.raw_record`), which never leaves this crate.
#[derive(Clone, Debug, PartialEq)]
pub struct VisitLog {
    pub log: StoredLog,
    pub(crate) raw_record_id: Option<Uuid>,
}

impl VisitLog {
    fn of(mut log: StoredLog) -> Self {
        let raw_record_id = raw_copy::record_id_of(&log);
        raw_copy::strip_log(&mut log);
        VisitLog { log, raw_record_id }
    }
}

/// The answer of [`TelemetryStore::read_visit_logs`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VisitLogs {
    /// Oldest first.
    pub logs: Vec<VisitLog>,
    /// False when the visit can have more records than these.
    pub complete: bool,
}

/// Whether a record is one of `visit`.
fn is_of_visit(r: &StoredLog, visit: &str) -> bool {
    !visit.is_empty()
        && attr(&r.attributes, ATTR_VISIT).and_then(StoredValue::as_text) == Some(visit)
}

/// The telemetry store: one storage tenant per Ruum tenant.
#[async_trait]
pub trait TelemetryStore: Send + Sync {
    /// Drops records that exceed this store's size limits (Loki `MAX_LOG_LINE`, Mimir
    /// `MAX_LABEL_VALUE`) before metering and writing, so skipped records are neither counted
    /// as stored nor metered (backlog P-98). The default drops nothing (memory store).
    fn filter_for_store(&self, _batch: &mut ClassifiedBatch) -> WriteSkipped {
        WriteSkipped::default()
    }

    /// Writes classified records into the storage tenant of `identity.tenant`. The storage
    /// tenant comes only from the identity.
    async fn write(&self, identity: &SourceIdentity, batch: ClassifiedBatch) -> Result<()>;

    /// Private lookup for issue consent. Ordinary reads strip both private attributes.
    async fn raw_record(
        &self,
        tenant: TenantId,
        app: NodeId,
        record: &raw_copy::RecordId,
    ) -> Result<Option<String>>;

    /// Which source wrote the record of a locator (the identity that the pipeline stamped):
    /// the environment and the deployment decide its pseudonym key.
    async fn raw_record_source(
        &self,
        tenant: TenantId,
        app: NodeId,
        record: &raw_copy::RecordId,
    ) -> Result<Option<SourceIdentity>>;

    /// Reads records of the storage tenant `tenant` that match `filter`, oldest first. Never a
    /// record of another tenant, whatever the filter says.
    async fn read(&self, tenant: TenantId, filter: &TelemetryFilter) -> Result<ClassifiedBatch>;

    /// Reads the log records of a visit: what its browser sent and what the app's backend logged in
    /// its traces, the `query.limit` newest, oldest first. The work of one call has a bound; when
    /// a record may be missing because of it, the answer is not [`complete`](VisitLogs::complete).
    async fn read_visit_logs(&self, tenant: TenantId, query: &VisitLogsQuery) -> Result<VisitLogs>;

    /// Deletes the log records of the storage tenant `tenant` from before `before` (backlog
    /// T-323, [`retention`]). A store may take minutes to leave them out of its answers and longer
    /// to delete them from its files; the day between two sweeps covers both.
    async fn expire_logs(&self, tenant: TenantId, before: OffsetDateTime) -> Result<()>;

    /// Counts the metrics and traces of `tenant` older than `before` (backlog T-512). Changes
    /// nothing.
    async fn count_old_metrics_and_traces(
        &self,
        _tenant: TenantId,
        _before: OffsetDateTime,
    ) -> Result<OldRecords> {
        Ok(OldRecords::default())
    }

    /// Deletes the metrics and traces of `tenant` older than `before`. `None`: this store cannot
    /// delete them for one tenant, and nothing changed (Mimir and Tempo, T-512).
    async fn expire_metrics_and_traces(
        &self,
        _tenant: TenantId,
        _before: OffsetDateTime,
    ) -> Result<Option<OldRecords>> {
        Ok(None)
    }
}

// ---------------------------------------------------------------------------- keys

/// The domain of the per-app telemetry key.
pub const APP_KEY_DOMAIN: &str = "ruum/telemetry/v1/";

/// The pseudonym key of one app's telemetry (provisional decision of card O-1a, for decision
/// 0006):
///
/// ```text
/// app_key = HMAC-SHA-256(tenant_key, "ruum/telemetry/v1/" || app_node_id)
/// ```
///
/// with the node ID in its text form (lowercase, with hyphens). So pseudonyms are pairwise per
/// app (design 9.6) and differ from the database pseudonyms of step 2 (`'db:' || node`, or the
/// tenant key itself). A pseudonym is then `privacy::HmacPseudonymizer` with this key:
/// `'p_' || hex(HMAC-SHA-256(app_key, canonical_text(v)))[..12]`.
pub fn app_telemetry_key(tenant_key: &PseudonymKey, app: NodeId) -> PseudonymKey {
    let msg = format!("{APP_KEY_DOMAIN}{}", app.as_uuid().hyphenated());
    PseudonymKey::from_bytes(hmac_sha256(tenant_key.as_bytes(), msg.as_bytes()))
}

/// The domain of a preview deployment's key, below the app key.
pub const PREVIEW_KEY_DOMAIN: &str = "ruum/telemetry/v1/preview/";

/// The pseudonym key that the pipeline uses for the records of `source` (Kimi run 14, O-2
/// finding 1; backlog P-107):
///
/// ```text
/// live:    app_key
/// preview: HMAC-SHA-256(app_key, "ruum/telemetry/v1/preview/" || deployment_id)
/// ```
///
/// An agent with `edit` can deploy a preview without a person. If a preview used the app key,
/// its code could log guessed values in a `personal` field, and the stored pseudonyms would
/// then find live records through `searchAppLogs?q=p_...`: the guess-testing oracle that
/// decision 0006-8 closes by making `computeAppPseudonym` users only. With a key per preview
/// deployment, a pseudonym that a preview stored matches no live record and no record of
/// another preview. `computeAppPseudonym` answers with the live key.
pub fn source_telemetry_key(tenant_key: &PseudonymKey, source: &SourceIdentity) -> PseudonymKey {
    let app_key = app_telemetry_key(tenant_key, source.app);
    match source.environment {
        Environment::Live => app_key,
        Environment::Preview => {
            let msg = format!("{PREVIEW_KEY_DOMAIN}{}", source.deployment.hyphenated());
            PseudonymKey::from_bytes(hmac_sha256(app_key.as_bytes(), msg.as_bytes()))
        }
    }
}

/// HMAC-SHA-256 (RFC 2104) on `sha2`, for a key of at most one block (64 bytes). The same
/// construction as the private one of `privacy` (which this card may not change); the tests
/// check it against RFC 4231 and against `PseudonymKey::derive_for_database`.
pub(crate) fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut block_key = [0u8; BLOCK];
    if key.len() > BLOCK {
        block_key[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block_key[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK];
    let mut opad = [0x5cu8; BLOCK];
    for i in 0..BLOCK {
        ipad[i] ^= block_key[i];
        opad[i] ^= block_key[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner);
    outer.finalize().into()
}

// ---------------------------------------------------------------------------- ingest

/// [`TelemetryIngest`] for any store: reads the classes, the tenant key and the secrets, runs
/// [`classify::process`], writes the result and meters the bytes.
pub struct PipelineIngest {
    services: Option<crate::Services>,
    store: Arc<dyn TelemetryStore>,
    classes: Arc<dyn FieldClassSource>,
    secrets: Arc<dyn SecretSource>,
    keys: TenantKeys,
    usage: Arc<dyn UsageSink>,
    limits: Limits,
    visit_keys: Option<(
        Arc<raw_copy::RawCopies>,
        Arc<dyn crate::apps::store::AppStore>,
    )>,
}

impl PipelineIngest {
    pub fn new(
        store: Arc<dyn TelemetryStore>,
        classes: Arc<dyn FieldClassSource>,
        secrets: Arc<dyn SecretSource>,
        keys: TenantKeys,
        usage: Arc<dyn UsageSink>,
    ) -> Self {
        PipelineIngest {
            services: None,
            store,
            classes,
            secrets,
            keys,
            usage,
            limits: Limits::default(),
            visit_keys: None,
        }
    }

    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }
}

#[async_trait]
impl TelemetryIngest for PipelineIngest {
    async fn ingest(&self, identity: &SourceIdentity, batch: Batch) -> Result<IngestReport> {
        Ok(self.ingest_scoped(identity, batch, None).await?.0)
    }

    async fn ingest_visit(
        &self,
        identity: &SourceIdentity,
        visit: &raw_copy::Visit,
        batch: Batch,
    ) -> Result<(IngestReport, Vec<raw_copy::RecordId>)> {
        if visit.source != *identity {
            return Err(crate::Error::api(
                crate::ErrorCode::PermissionDenied,
                "The visit belongs to another source.",
            ));
        }
        let (copies, apps) = self
            .visit_keys
            .as_ref()
            .ok_or_else(|| crate::Error::Internal("Visit ingest is unavailable.".into()))?;
        let app = apps
            .get_app(identity.tenant, identity.app)
            .await?
            .ok_or_else(|| crate::Error::not_found("app"))?;
        self.ingest_scoped(
            identity,
            batch,
            Some((copies, visit, app.settings.raw_copy_days)),
        )
        .await
    }
}

impl PipelineIngest {
    pub(super) async fn ingest_scoped(
        &self,
        identity: &SourceIdentity,
        batch: Batch,
        visit: Option<(&raw_copy::RawCopies, &raw_copy::Visit, u32)>,
    ) -> Result<(IngestReport, Vec<raw_copy::RecordId>)> {
        // The storage tenant comes only from the identity, never from a record.
        let target = *identity;
        let classes = self.classes.classes(identity.tenant, identity.app).await?;
        let tenant_key = self.keys.tenant_key(identity.tenant).await?;
        let pseudonymizer = HmacPseudonymizer::new(source_telemetry_key(&tenant_key, identity));
        let secret_values = self.secrets.secrets(identity).await?;
        let matcher = secrets::SecretMatcher::new(secret_values.iter().map(|s| s.expose()));
        let subject = visit.as_ref().map(|(_, v, _)| v.subject());
        let visit = visit.filter(|(_, _, days)| *days > 0);
        let mut captured = raw_copy::CapturedBatch::default();
        let (mut out, mut report) = classify::classify_batch(
            identity,
            batch,
            &classes,
            &pseudonymizer,
            &matcher,
            &self.limits,
            visit.as_ref().map(|_| &mut captured),
        );
        let records = match visit {
            Some((copies, visit, days)) => {
                copies
                    .attach(identity, visit, days, &mut out, captured, &mut report)
                    .await?
            }
            None => Vec::new(),
        };
        let store_skipped = self.store.filter_for_store(&mut out);
        apply_store_skipped(&mut report, store_skipped);
        if !out.is_empty() {
            self.meter_and_write(
                identity,
                &target,
                out,
                &mut report,
                &matcher,
                &pseudonymizer,
                errors::Visitor::Workload(subject),
            )
            .await?;
        }
        Ok((report, records))
    }

    /// Routes the errors of `out` to their issues, charges the batch and stores it.
    ///
    /// - **Routing before charging** (backlog T-202): a batch that is refused because its errors
    ///   cannot be routed is not charged. It is refused only before the first write of the
    ///   routing: after that a failure leaves the errors that were not routed yet, also those of a
    ///   known issue, without an issue and not counted, and the batch is stored and charged once
    ///   (backlog T-589, [`errors::Monitor::prepare`]).
    /// - **Room for the charge before routing**: a full meter refuses the batch before any issue is
    ///   made, reopened or moved, because the routing cannot be undone.
    /// - **A cancelled batch is charged** (the sender's timeout) once its routing has begun: it may
    ///   have made issues ([`ChargeUnlessRefused`]).
    /// - **Charging before storing**: when metering fails, nothing is stored (no stored telemetry
    ///   without usage). A store failure after it charges bytes that were not stored, for the whole
    ///   batch or for one signal; that is the safe side for budgets and hard caps (design 21.5).
    ///   The attributes that the routing adds are not charged.
    /// - **One signal at a time** (backlog P-98): a failure of the first signal refuses the batch,
    ///   and nothing is stored. After that, a signal that the store refuses is left out of the
    ///   report's counts and the batch succeeds: a sender that sent it again would store the
    ///   other signals twice.
    #[allow(clippy::too_many_arguments)]
    async fn meter_and_write(
        &self,
        identity: &SourceIdentity,
        target: &SourceIdentity,
        mut out: ClassifiedBatch,
        report: &mut IngestReport,
        matcher: &secrets::SecretMatcher,
        pseudonymizer: &HmacPseudonymizer,
        visitor: errors::Visitor<'_>,
    ) -> Result<()> {
        let bytes = out.byte_size();
        let event = UsageEvent {
            tenant: identity.tenant,
            app: identity.app,
            deployment: None,
            // Charged to the app, never a visitor (decision 0006-18, card G-2).
            charged: Charged::App,
            meter: Meter::TelemetryBytes,
            quantity: i64::try_from(bytes).unwrap_or(i64::MAX),
            at: crate::now(),
        };
        let charge = self.usage.hold(event).await?;
        let mut routed = match &self.services {
            Some(s) => {
                let monitor = &s.telemetry.monitor;
                // Queue space first, so a busy queue leaves no issue write behind.
                let reserved = monitor.reserve(s, identity, &out.logs).await?;
                let charge = ChargeUnlessRefused(Some(charge));
                match monitor
                    .prepare(s, identity, &mut out.logs, matcher, pseudonymizer, visitor)
                    .await
                {
                    Ok(counts) => {
                        drop(charge);
                        Some((monitor, counts, reserved))
                    }
                    Err(e) => {
                        charge.refuse();
                        return Err(e);
                    }
                }
            }
            None => {
                charge.commit();
                None
            }
        };
        report.bytes = bytes as u64;

        let ClassifiedBatch {
            logs,
            metrics,
            spans,
        } = out;
        let mut stored_one = false;
        if !logs.is_empty() {
            let part = ClassifiedBatch {
                logs,
                ..Default::default()
            };
            match routed.take() {
                Some((monitor, counts, reserved)) => {
                    monitor
                        .write(self.store.as_ref(), target, part, counts, reserved)
                        .await?;
                }
                None => self.store.write(target, part).await?,
            }
            stored_one = true;
        }
        for (part, stored) in [
            (
                ClassifiedBatch {
                    metrics,
                    ..Default::default()
                },
                &mut report.stored_metrics,
            ),
            (
                ClassifiedBatch {
                    spans,
                    ..Default::default()
                },
                &mut report.stored_spans,
            ),
        ] {
            if part.is_empty() {
                continue;
            }
            match self.store.write(target, part).await {
                Ok(()) => stored_one = true,
                Err(e) if !stored_one => return Err(e),
                Err(e) => {
                    tracing::warn!(tenant = %identity.tenant, app = %identity.app, error = %e,
                        records = *stored,
                        "a signal of a stored batch could not be stored; its records are lost");
                    *stored = 0;
                }
            }
        }
        Ok(())
    }
}

/// The charge of a batch whose errors are being routed. It is recorded when this is dropped, also
/// when the request is cancelled in the middle: a sender with a short timeout gets no issues for
/// free. Only a batch that is refused is not charged ([`Self::refuse`]).
struct ChargeUnlessRefused<'a>(Option<Box<dyn HeldUsage + 'a>>);

impl ChargeUnlessRefused<'_> {
    fn refuse(mut self) {
        self.0 = None;
    }
}

impl Drop for ChargeUnlessRefused<'_> {
    fn drop(&mut self) {
        if let Some(charge) = self.0.take() {
            charge.commit();
        }
    }
}

/// Takes the records that the store would refuse for their size out of the report's counts.
fn apply_store_skipped(report: &mut IngestReport, skipped: WriteSkipped) {
    if skipped.logs > 0 {
        report.stored_logs = report.stored_logs.saturating_sub(skipped.logs);
        *report.dropped.entry(DropReason::ValueTooLong).or_default() += skipped.logs;
    }
    if skipped.metrics > 0 {
        report.stored_metrics = report.stored_metrics.saturating_sub(skipped.metrics);
        *report.dropped.entry(DropReason::ValueTooLong).or_default() += skipped.metrics;
    }
    report.raw_copies_skipped += skipped.raw_copies_stripped;
}

// ---------------------------------------------------------------------------- browser ingest (G-2)

/// Gateway-verified identity metadata of a browser batch (card G-2). Never read from the client
/// body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserMeta {
    pub app_host: Option<String>,
    /// The coarse browser family the gateway derived from the User-Agent (`Chrome`,
    /// `Firefox`, `Safari`, `Edge`), from the request envelope, never from the body. Other
    /// values are ignored. Older gateways omit it.
    pub browser: Option<String>,
    /// The gateway's hash of the page's code (never the code itself).
    pub visit: String,
    /// The pairwise subject of the visitor (`pairwise:...` or `anonymous:...`), from the session.
    pub user: String,
}

/// One browser log event ready for [`PipelineIngest::ingest_browser`].
pub struct BrowserLogInput {
    pub record: LogRecord,
    /// One of `error`, `unhandled_rejection`, `console_error`, `failed_request`, `breadcrumb`.
    pub kind: String,
    /// The path without query string or fragment (personal until a person confirms `url.path`).
    pub route: Option<String>,
    /// Verified by the gateway against its visit-to-trace map; `None` otherwise.
    pub trace_id: Option<String>,
}

/// A browser telemetry batch ready for [`PipelineIngest::ingest_browser`].
#[derive(Default)]
pub struct BrowserBatchInput {
    pub logs: Vec<BrowserLogInput>,
    pub metrics: Vec<MetricPoint>,
}

fn merge_ingest_report(dst: &mut IngestReport, src: IngestReport) {
    dst.stored_logs += src.stored_logs;
    dst.stored_metrics += src.stored_metrics;
    dst.stored_spans += src.stored_spans;
    for (reason, count) in src.dropped {
        *dst.dropped.entry(reason).or_default() += count;
    }
    dst.secrets_redacted += src.secrets_redacted;
    dst.pseudonymized += src.pseudonymized;
    dst.hidden += src.hidden;
    dst.labels_dropped += src.labels_dropped;
    dst.reserved_dropped += src.reserved_dropped;
    dst.invalid_names_dropped += src.invalid_names_dropped;
    dst.unknown_fields.extend(src.unknown_fields);
}

impl PipelineIngest {
    /// Runs the privacy pipeline on a batch from the authenticated `browser` source (card G-2).
    ///
    /// Every user-controlled message, stack, template and field goes through
    /// [`classify::process`] before storage. After classification, the core stamps the reserved
    /// `ruum.*` markers (`ruum.origin = "frontend"`, `ruum.source = "browser"`,
    /// `ruum.rollback_signal = false`, `ruum.browser.kind`, `ruum.visit`, `ruum.user`), the
    /// `url.path` by its class ([`browser::scrub_route`]), and gateway-verified `trace_id`, so browser events never count toward
    /// automatic rollback (W-3c) and O-3a can cap their fingerprints.
    pub async fn ingest_browser(
        &self,
        source: &source::BrowserSource,
        identity: &SourceIdentity,
        meta: &BrowserMeta,
        input: BrowserBatchInput,
    ) -> Result<IngestReport> {
        Ok(self
            .ingest_browser_visit(source, identity, meta, input, None)
            .await?
            .0)
    }

    /// [`Self::ingest_browser`] that keeps the raw copy of a signed-in visitor's `personal`
    /// values under `visit` (card G-4, backlog T-168), like [`TelemetryIngest::ingest_visit`]:
    /// only with a gateway-verified visit whose subject the core took from its own session
    /// store, only when the app keeps raw copies, and never after an erasure marked the
    /// subject in this app (T-183). Returns the locators of the records with a raw copy.
    pub async fn ingest_browser_visit(
        &self,
        _source: &source::BrowserSource,
        identity: &SourceIdentity,
        meta: &BrowserMeta,
        input: BrowserBatchInput,
        visit: Option<&raw_copy::Visit>,
    ) -> Result<(IngestReport, Vec<raw_copy::RecordId>)> {
        let target = *identity;
        let classes = self.classes.classes(identity.tenant, identity.app).await?;
        let tenant_key = self.keys.tenant_key(identity.tenant).await?;
        let pseudonymizer = HmacPseudonymizer::new(source_telemetry_key(&tenant_key, identity));
        let secret_values = self.secrets.secrets(identity).await?;
        let matcher = secrets::SecretMatcher::new(secret_values.iter().map(|s| s.expose()));

        // The raw copy: a verified visit of this source and an app that keeps the copy.
        let raw = match (visit, &self.visit_keys) {
            (Some(v), Some((copies, apps))) if v.source == *identity => {
                let days = apps
                    .get_app(identity.tenant, identity.app)
                    .await?
                    .map_or(0, |a| a.settings.raw_copy_days);
                (days > 0).then_some((copies.clone(), v, days))
            }
            _ => None,
        };
        let mut captured = raw_copy::CapturedBatch::default();

        let mut out = ClassifiedBatch::default();
        let mut report = IngestReport::default();

        for mut item in input.logs {
            // Labels and addresses are fields, so their class decides (review T-5, PV-3).
            browser::name_the_text(&item.kind, &mut item.record);
            let addresses = browser::addresses(&item.kind, &item.record);
            let host = meta.app_host.as_deref();
            let mut one = raw_copy::CapturedBatch::default();
            let (classified, r) = classify::classify_batch(
                identity,
                Batch {
                    logs: vec![item.record],
                    ..Default::default()
                },
                &classes,
                &pseudonymizer,
                &matcher,
                &self.limits,
                raw.as_ref().map(|_| &mut one),
            );
            merge_ingest_report(&mut report, r);
            if let Some(mut stored) = classified.logs.into_iter().next() {
                if raw.is_some() {
                    captured.logs.push(one.logs.pop().unwrap_or_default());
                }
                // Only the core sets these: a client field of the same name never shadows the
                // scrubbed route or the trace ID that the gateway verified (Kimi review of G-2,
                // finding 3).
                stored
                    .attributes
                    .retain(|a| a.key != LOG_TRACE_ID && a.key != "url.path");
                // An address that nobody classified is personal by its segments, so the record
                // still says which kind of request failed.
                for (name, address) in addresses {
                    if let Some(f) = stored
                        .fields
                        .iter_mut()
                        .find(|f| f.key == name && matches!(f.value, StoredValue::Pseudonym(_)))
                        && let Some(v) = browser::scrub_route(
                            &address,
                            name,
                            host,
                            &classes,
                            &pseudonymizer,
                            &matcher,
                            &mut report,
                        )
                    {
                        f.value = v;
                    }
                }
                if let Some(route) = item.route.as_deref()
                    && let Some(val) = browser::scrub_route(
                        route,
                        "url.path",
                        host,
                        &classes,
                        &pseudonymizer,
                        &matcher,
                        &mut report,
                    )
                {
                    stored.attributes.push(StoredAttribute {
                        key: "url.path".to_owned(),
                        value: val,
                    });
                }
                if let Some(tid) = item.trace_id
                    && is_trace_id(&tid)
                    && !matcher.contains(&tid)
                {
                    stored
                        .attributes
                        .push(StoredAttribute::text(LOG_TRACE_ID, tid));
                }
                stored.attributes.push(StoredAttribute::text(
                    ATTR_ORIGIN,
                    LogOrigin::Frontend.as_str(),
                ));
                stored
                    .attributes
                    .push(StoredAttribute::text(ATTR_SOURCE, "browser"));
                stored.attributes.push(StoredAttribute {
                    key: ATTR_ROLLBACK_SIGNAL.to_owned(),
                    value: StoredValue::Bool(false),
                });
                stored
                    .attributes
                    .push(StoredAttribute::text(ATTR_BROWSER_KIND, item.kind));
                if !meta.visit.is_empty() && !matcher.contains(&meta.visit) {
                    stored
                        .attributes
                        .push(StoredAttribute::text(ATTR_VISIT, meta.visit.clone()));
                }
                if !meta.user.is_empty() && !matcher.contains(&meta.user) {
                    stored
                        .attributes
                        .push(StoredAttribute::text(ATTR_USER, meta.user.clone()));
                }
                if let Some(family) = errors::browser_family(meta.browser.as_deref()) {
                    stored
                        .attributes
                        .push(StoredAttribute::text(errors::BROWSER, family));
                }
                out.logs.push(stored);
            }
        }

        if !input.metrics.is_empty() {
            let (classified, r) = classify::process(
                identity,
                Batch {
                    metrics: input.metrics,
                    ..Default::default()
                },
                &classes,
                &pseudonymizer,
                &matcher,
                &self.limits,
            );
            merge_ingest_report(&mut report, r);
            for mut m in classified.metrics {
                m.labels.push(StoredAttribute::text(
                    ATTR_ORIGIN,
                    LogOrigin::Frontend.as_str(),
                ));
                m.labels.push(StoredAttribute::text(ATTR_SOURCE, "browser"));
                m.labels.push(StoredAttribute {
                    key: ATTR_ROLLBACK_SIGNAL.to_owned(),
                    value: StoredValue::Bool(false),
                });
                out.metrics.push(m);
            }
        }

        let records = match &raw {
            Some((copies, visit, days)) => {
                copies
                    .attach(identity, visit, *days, &mut out, captured, &mut report)
                    .await?
            }
            None => Vec::new(),
        };

        let store_skipped = self.store.filter_for_store(&mut out);
        apply_store_skipped(&mut report, store_skipped);
        if !out.is_empty() {
            self.meter_and_write(
                identity,
                &target,
                out,
                &mut report,
                &matcher,
                &pseudonymizer,
                errors::Visitor::Browser(meta),
            )
            .await?;
        }
        Ok((report, records))
    }
}
