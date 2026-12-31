//! The core side of the report origin (card G-4; `contracts/apps/gateway.openapi.yaml`
//! `previewAppReport` and `createAppReport`; design 9.7).
//!
//! The gateway sends what it knows of the reporter's visit ([`ReportVisitWire`]): its own
//! cookies and visit map, never a client value. The internal route resolves the reporter
//! ([`Reporter`]) from the core's own session store (a signed-in visitor) or takes the gateway's
//! anonymous subject. Then:
//!
//! - [`visit_records`] reads the log records of **this visit of this app** from the telemetry
//!   store: the browser records whose `ruum.visit` is the visit and whose `ruum.user` is the
//!   reporter, and the backend records of the traces the gateway started for the visit. Records
//!   about other visitors never match. At most [`MAX_RECORDS`].
//! - [`preview`] lists the records with `personal` fields and the field names. Free text (the
//!   text of a record without a template, an exception message, a stack) and an address with a
//!   stand-in in it count as `personal` fields too: patterns find no names (review T-5, PV-4);
//!   the preview has the template and the stored text of the records that the reporter's own
//!   browser sent, and only the time, level and field names of a server's records. A record with a raw copy in the gateway's visit map shows the reporter's own values, decrypted with the
//!   reporter's subject (the raw copy's key is bound to it, so another person's copy never
//!   opens); every other record shows `null`.
//! - [`file`] attaches only the records that the reporter saw: the page sends the IDs of the
//!   preview's records ([`record_key`]), and a record with `personal` fields that came or
//!   changed since stays out. It holds raw copies only while a field can still be revealed:
//!   the locators of removed fields are dropped, so a removal never makes an original live
//!   longer.
//! - [`file`] applies the choices (`include` only for a field with a raw copy; `pseudonymise`
//!   by default; `remove`) and files the issue through [`IssueService::file_report`] (the bug
//!   template, the raw-copy hold, the receipt token for a reporter who cannot see the issue).
//!   [`sees_issues`] decides it by `view` on the folder of the app's issues, not by a tenant
//!   role (review of G-4, finding 4): a guest with a share of the app only, or a signed-in
//!   outsider of a public app, gets a receipt token and no issue id.

use super::reports::{FieldChoice, FileReport};
use super::service::IssueService;
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::identity::app_sign_in::AppEnv;
use crate::identity::app_sign_in::wire::{
    AppReportFiled, AppReportWire, ReportPreviewField, ReportPreviewRecord, ReportPreviewWire,
    ReportVisitWire,
};
use crate::ids::UserId;
use crate::runtime::Environment;
use crate::services::Services;
use crate::telemetry::classify::is_free_text_attribute;
use crate::telemetry::raw_copy::RecordId;
use crate::telemetry::scrub::PERSON_MARKER;
use crate::telemetry::{
    ATTR_USER, ATTR_VISIT, AttrValue, StoredLog, StoredValue, VisitLogs, VisitLogsQuery, attr,
    is_browser_log, is_trace_id,
};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use time::Duration;

/// The most records a report offers or attaches (`ReportPreview.records.maxItems`).
pub const MAX_RECORDS: usize = 200;
/// The most traces of a visit that a report reads. The gateway keeps the newest 64 per visit, so a
/// visit with so many can have had more.
pub const MAX_TRACES: usize = crate::telemetry::MAX_VISIT_TRACES;
/// How far back a report reads the records of a visit.
pub const VISIT_WINDOW: Duration = Duration::hours(24);
/// The longest read of a visit's records (provisional): shorter than the 10 seconds that the
/// gateway waits for a preview or a report.
pub const VISIT_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// The longest description (`AppReport.description.maxLength`).
pub const MAX_DESCRIPTION: usize = 5000;
/// The longest title made from the description.
const MAX_TITLE: usize = 120;
/// The longest value of a context entry.
const MAX_CONTEXT_VALUE: usize = 500;

/// Who files a report, resolved by the core: never a value of the gateway's client.
#[derive(Clone, Debug)]
pub struct Reporter {
    /// `pairwise:<22>` of a signed-in visitor (from the core's session store) or
    /// `anonymous:<22>` (the gateway's anonymous subject of the visit).
    pub subject: String,
    /// The person of a signed-in visitor.
    pub user: Option<UserId>,
}

impl Reporter {
    fn signed_in(&self) -> bool {
        self.subject.starts_with("pairwise:")
    }

    /// The 22 characters after the prefix (`issue_reports.reporter` holds no colon).
    fn short(&self) -> Result<String> {
        self.subject
            .split_once(':')
            .map(|(_, s)| s.to_string())
            .ok_or_else(|| invalid("the reporter has no subject"))
    }
}

fn invalid(message: &str) -> Error {
    Error::Api(ApiError::new(ErrorCode::ValidationFailed, message))
}

/// One record of the visit, with the names of its `personal` fields and its raw-copy locator.
pub struct VisitRecord {
    pub log: StoredLog,
    pub raw: Option<RecordId>,
    pub personal: Vec<String>,
}

fn level(l: &StoredLog) -> &'static str {
    use crate::telemetry::Severity::*;
    match l.severity {
        Trace => "trace",
        Debug => "debug",
        Info => "info",
        Warn => "warn",
        Error => "error",
        Fatal => "fatal",
    }
}

/// The name of the free text of a record without a template (the raw copy's path name).
const TEXT_FIELD: &str = "text";

/// The `personal` fields of a stored record, never a `ruum.*` attribute, each with its stored
/// text when it has one: the fields and attributes that hold a pseudonym (none), free text, and
/// an address with a stand-in in it (the scrubbed text).
fn personal_fields(l: &StoredLog) -> BTreeMap<String, Option<String>> {
    let mut out = BTreeMap::new();
    for a in l.fields.iter().chain(&l.attributes) {
        if a.key.starts_with("ruum.") {
            continue;
        }
        match &a.value {
            StoredValue::Pseudonym(_) => {
                out.entry(a.key.clone()).or_insert(None);
            }
            StoredValue::Text(t)
                if !t.is_empty()
                    && (is_free_text_attribute(&a.key) || t.contains(PERSON_MARKER)) =>
            {
                out.insert(a.key.clone(), Some(t.clone()));
            }
            _ => {}
        }
    }
    if let Some(t) = l.text.as_ref().filter(|t| !t.is_empty()) {
        out.insert(TEXT_FIELD.into(), Some(t.clone()));
    }
    out
}

/// The names of the `personal` fields of a record: those of its raw copy first.
fn personal_names(l: &StoredLog, raw: Option<&RecordId>) -> Vec<String> {
    let mut names = raw.map(raw_names).unwrap_or_default();
    for n in personal_fields(l).into_keys() {
        if !names.contains(&n) {
            names.push(n);
        }
    }
    names
}

fn short_hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex()[..32].to_string()
}

/// The ID of a record in a preview: a hash of the stored record. With `shown`, the raw copy
/// whose values the preview showed, a second hash after a dot proves which one it was.
pub fn record_key(l: &StoredLog, shown: Option<&RecordId>) -> Result<String> {
    let bytes = serde_json::to_vec(&(l.time.unix_timestamp_nanos().to_string(), l))
        .map_err(|e| Error::Internal(format!("record key: {e}")))?;
    let id = short_hash(&bytes);
    Ok(match shown {
        Some(raw) => format!("{id}.{}", short_hash(raw.id.as_bytes())),
        None => id,
    })
}

/// Leaves the records that the reporter saw. A record without `personal` fields was only
/// counted and stays. One with them stays when the preview had it, and keeps its raw copy only
/// when the preview showed the values of that copy, so a choice never covers an unseen value.
fn keep_seen(records: Vec<VisitRecord>, seen: &[String]) -> Result<Vec<VisitRecord>> {
    let seen: BTreeSet<(&str, &str)> = seen
        .iter()
        .map(|s| s.split_once('.').unwrap_or((s, "")))
        .collect();
    let mut out = Vec::with_capacity(records.len());
    for r in records {
        if r.personal.is_empty() {
            out.push(r);
            continue;
        }
        let id = record_key(&r.log, None)?;
        let proof = r.raw.as_ref().map(|raw| short_hash(raw.id.as_bytes()));
        if proof.is_some_and(|p| seen.contains(&(&id, &p))) {
            out.push(r);
        } else if seen.iter().any(|(s, _)| *s == id) {
            out.push(without_raw(r));
        }
    }
    Ok(out)
}

fn without_raw(mut r: VisitRecord) -> VisitRecord {
    r.raw = None;
    r.personal = personal_names(&r.log, None);
    r
}

/// The raw-copy locators with only the fields that a person may still see: chosen `include`,
/// or `pseudonymise`, which the reporter can allow later. A record without such a field needs
/// no raw copy, so nothing holds it.
fn revealable(records: &[VisitRecord], choices: &BTreeMap<String, FieldChoice>) -> Vec<RecordId> {
    records
        .iter()
        .filter_map(|r| {
            let mut id = r.raw.clone()?;
            id.available_fields.retain(|path| {
                matches!(
                    choices.get(crate::telemetry::path_name(path)),
                    Some(FieldChoice::Include | FieldChoice::Pseudonymise)
                )
            });
            (!id.available_fields.is_empty()).then_some(id)
        })
        .collect()
}

/// The field names of a raw-copy locator (its selection paths by name, in order, once each).
fn raw_names(r: &RecordId) -> Vec<String> {
    let mut seen = BTreeSet::new();
    r.available_fields
        .iter()
        .map(|p| crate::telemetry::path_name(p).to_string())
        .filter(|n| seen.insert(n.clone()))
        .collect()
}

fn environment(e: AppEnv) -> Environment {
    match e {
        AppEnv::Live => Environment::Live,
        AppEnv::Preview => Environment::Preview,
    }
}

/// The records of a visit, newest last.
pub struct VisitRecords {
    pub records: Vec<VisitRecord>,
    /// False when the visit can have more records than these.
    pub complete: bool,
}

/// The records of the reporter's own visit (see the module docs). `503 unavailable` when the
/// telemetry reads are busy or this one takes too long.
pub async fn visit_records(
    s: &Services,
    v: &ReportVisitWire,
    reporter: &Reporter,
) -> Result<VisitRecords> {
    let _permit = s.telemetry.permit_visit(v.tenant_id)?;
    let store = s.telemetry.store();
    let now = crate::now();
    let traces: Vec<String> = v
        .traces
        .iter()
        .map(String::as_str)
        .filter(|t| is_trace_id(t))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .take(MAX_TRACES)
        .map(str::to_owned)
        .collect();
    let query = VisitLogsQuery {
        app: v.app_id,
        environment: environment(v.environment),
        from: now - VISIT_WINDOW,
        to: now + Duration::minutes(5),
        visit: v.visit.clone(),
        trace_ids: traces,
        limit: MAX_RECORDS,
    };
    let VisitLogs { mut logs, complete } = tokio::time::timeout(
        VISIT_READ_TIMEOUT,
        store.read_visit_logs(v.tenant_id, &query),
    )
    .await
    .map_err(|_| {
        Error::Api(
            ApiError::new(ErrorCode::Unavailable, "reading the visit logs timed out")
                .with_hint("try again in a moment")
                .with_retry_after(5),
        )
    })??;
    // The browser records of the visit belong to this reporter only.
    logs.retain(|entry| {
        let of_browser =
            is_browser_log(&entry.log) || attr(&entry.log.attributes, ATTR_VISIT).is_some();
        !of_browser
            || attr(&entry.log.attributes, ATTR_USER).and_then(StoredValue::as_text)
                == Some(reporter.subject.as_str())
    });
    // Raw-copy locators of the gateway's visit map, each for the record with its ID (two records
    // can have the same time). Only a signed-in reporter has raw copies.
    let mut by_id: BTreeMap<uuid::Uuid, &RecordId> = if reporter.signed_in() {
        v.records
            .iter()
            .filter(|r| r.trace_id.is_none())
            .map(|r| (r.id, r))
            .collect()
    } else {
        BTreeMap::new()
    };
    let mut out = Vec::with_capacity(logs.len());
    for entry in logs {
        let raw = if is_browser_log(&entry.log) {
            entry
                .raw_record_id
                .and_then(|id| by_id.remove(&id))
                .cloned()
        } else {
            None
        };
        let personal = personal_names(&entry.log, raw.as_ref());
        out.push(VisitRecord {
            log: entry.log,
            raw,
            personal,
        });
    }
    Ok(VisitRecords {
        records: out,
        complete: complete && v.traces.len() < MAX_TRACES,
    })
}

/// Whether the app keeps raw copies (`raw_copy_days` above 0).
async fn keeps_raw_copy(s: &Services, v: &ReportVisitWire) -> Result<bool> {
    Ok(s.apps
        .store()
        .get_app(v.tenant_id, v.app_id)
        .await?
        .is_some_and(|a| a.settings.raw_copy_days > 0))
}

fn text_of(v: &AttrValue) -> String {
    match v {
        AttrValue::Str(s) => s.clone(),
        AttrValue::Int(i) => i.to_string(),
        AttrValue::Float(f) => f.to_string(),
        AttrValue::Bool(b) => b.to_string(),
    }
}

/// `previewAppReport`: the records of the visit with `personal` fields, each field with the
/// reporter's own value when the raw copy exists, else `null`; the other records only counted.
pub async fn preview(
    s: &Services,
    v: &ReportVisitWire,
    reporter: &Reporter,
) -> Result<ReportPreviewWire> {
    let VisitRecords { records, complete } = visit_records(s, v, reporter).await?;
    let raw_copy = reporter.signed_in() && keeps_raw_copy(s, v).await?;
    let readable = match raw_copy {
        true => Some(s.telemetry.raw_copies.readable(v.tenant_id).await?),
        false => None,
    };
    let mut out = ReportPreviewWire {
        raw_copy,
        may_have_more: !complete,
        ..Default::default()
    };
    for r in records {
        if r.personal.is_empty() {
            out.records_without_personal_fields += 1;
            continue;
        }
        // Every value of a name: a record can have two fields of one name.
        let mut values: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut shown = None;
        if let (Some(readable), Some(id)) = (&readable, &r.raw) {
            // The reporter's own values: the day key is bound to the reporter's subject, so a
            // copy of anybody else never opens. A copy that is gone shows `null`.
            if let Ok(opened) = s
                .telemetry
                .raw_copies
                .reveal_readable(
                    readable,
                    v.tenant_id,
                    v.app_id,
                    &reporter.subject,
                    std::slice::from_ref(id),
                    &id.available_fields,
                )
                .await
            {
                shown = Some(id);
                for fields in opened.into_values() {
                    for (path, value) in fields {
                        let of = values
                            .entry(crate::telemetry::path_name(&path).to_string())
                            .or_default();
                        let text = text_of(&value);
                        if !of.contains(&text) {
                            of.push(text);
                        }
                    }
                }
            }
        }
        // Only what the reporter's own browser sent: a server's log line is not for a visitor.
        let own = is_browser_log(&r.log);
        let mut stored = if own {
            personal_fields(&r.log)
        } else {
            BTreeMap::new()
        };
        out.records.push(ReportPreviewRecord {
            id: Some(record_key(&r.log, shown)?),
            at: r.log.time,
            level: level(&r.log).into(),
            template: r.log.template.clone().filter(|_| own),
            personal_fields: r
                .personal
                .iter()
                .map(|f| ReportPreviewField {
                    field: f.clone(),
                    value: values.remove(f).map(|v| v.join(", ")),
                    stored: stored.remove(f).flatten(),
                })
                .collect(),
        });
    }
    Ok(out)
}

/// True for a reference of a failed API answer (card ERR-1: ten Crockford base32 characters).
pub fn is_error_reference(r: &str) -> bool {
    const CROCKFORD: &[u8] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    r.len() == 10 && r.bytes().all(|b| CROCKFORD.contains(&b))
}

/// The context as the reporter saw it: only `route`, `browser`, `screen` and `app_version`, as
/// short strings (untrusted text).
fn context_of(raw: &Value) -> Value {
    let mut out = Map::new();
    if let Some(obj) = raw.as_object() {
        for key in ["route", "browser", "screen", "app_version"] {
            if let Some(Value::String(v)) = obj.get(key) {
                let v: String = v.chars().take(MAX_CONTEXT_VALUE).collect();
                // The route without its query string or fragment (as the browser script does).
                let v = if key == "route" {
                    v.split(['?', '#']).next().unwrap_or_default().to_string()
                } else {
                    v
                };
                out.insert(key.into(), Value::String(v));
            }
        }
    }
    Value::Object(out)
}

/// The title of the issue: the first line of the description, short.
fn title_of(description: &str) -> String {
    let line = description
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("Report");
    let mut t: String = line.chars().take(MAX_TITLE).collect();
    if line.chars().count() > MAX_TITLE {
        t.push('…');
    }
    t
}

/// The choices of the report, for the offered fields only: `include` only for a field with a
/// raw copy; a missing field takes `*`, else `pseudonymise`.
fn choices_of(
    requested: &BTreeMap<String, String>,
    records: &[VisitRecord],
    raw_copy: bool,
) -> Result<BTreeMap<String, FieldChoice>> {
    let mut parsed = BTreeMap::new();
    for (field, choice) in requested {
        let c = FieldChoice::parse(choice)
            .ok_or_else(|| invalid("a choice is include, pseudonymise or remove"))?;
        parsed.insert(field.clone(), c);
    }
    let all = parsed.get("*").copied();
    let mut with_raw = BTreeSet::new();
    let mut offered = BTreeSet::new();
    for r in records {
        for name in &r.personal {
            offered.insert(name.clone());
        }
        if let Some(id) = &r.raw {
            with_raw.extend(raw_names(id));
        }
    }
    let mut out = BTreeMap::new();
    for name in offered {
        let mut c = parsed
            .get(&name)
            .copied()
            .or(all)
            .unwrap_or(FieldChoice::Pseudonymise);
        if c == FieldChoice::Include && !(raw_copy && with_raw.contains(&name)) {
            c = FieldChoice::Pseudonymise;
        }
        out.insert(name, c);
    }
    Ok(out)
}

/// Whether the reporter can see the issues filed under `folder` in Ruum (`view` on the folder;
/// the issue inherits it). An anonymous reporter never can.
pub async fn sees_issues(
    s: &Services,
    tenant: crate::TenantId,
    folder: crate::NodeId,
    reporter: &Reporter,
) -> Result<bool> {
    let Some(user) = reporter.user else {
        return Ok(false);
    };
    let ctx = crate::Context {
        tenant,
        actor: crate::Actor::user(user),
        scope: None,
        idempotency_key: None,
    };
    match crate::authz::require(&*s.authz, &*s.nodes, &ctx, folder, crate::authz::Role::View).await
    {
        Ok(()) => Ok(true),
        Err(Error::Api(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

/// `createAppReport`: files the report as an issue of the app (see the module docs). An
/// [`ErrorCode::Unavailable`] says that nothing was stored, so the reporter may send it again.
pub async fn file(
    s: &Services,
    report: AppReportWire,
    reporter: &Reporter,
) -> Result<AppReportFiled> {
    let v = &report.visit;
    let description = report.description.trim();
    if description.is_empty() || report.description.chars().count() > MAX_DESCRIPTION {
        return Err(invalid("the description has 1 to 5000 characters"));
    }
    if let Some(r) = &report.error_reference
        && !is_error_reference(r)
    {
        return Err(invalid(
            "error_reference is ten Crockford base32 characters",
        ));
    }
    let records = if report.attach_logs {
        visit_records(s, v, reporter).await?.records
    } else {
        Vec::new()
    };
    let raw_copy = reporter.signed_in() && keeps_raw_copy(s, v).await?;
    let records = match &report.records {
        Some(seen) => keep_seen(records, seen)?,
        // A page or gateway of the previous release sends no IDs: nothing says which values the
        // reporter saw, so none is revealed or held. The records keep their stand-ins.
        None => records.into_iter().map(without_raw).collect(),
    };
    let choices = choices_of(&report.choices, &records, raw_copy)?;
    let raw_records: Vec<RecordId> = if raw_copy {
        revealable(&records, &choices)
    } else {
        Vec::new()
    };
    let issues: &IssueService = &s.issues;
    let folder = issues
        .store()
        .monitoring_folder(v.tenant_id, v.app_id)
        .await?
        .ok_or_else(|| Error::not_found("app"))?;
    let sees = sees_issues(s, v.tenant_id, folder, reporter).await?;
    let mut fields = Map::new();
    fields.insert("steps".into(), Value::String(description.to_string()));
    fields.insert("actual".into(), Value::String(description.to_string()));
    fields.insert(
        "app_version".into(),
        Value::String(v.deployment_id.to_string()),
    );
    let filed = issues
        .file_report(
            s,
            v.tenant_id,
            v.app_id,
            FileReport {
                parent_id: folder,
                template_id: "gallery:issue-bug".into(),
                title: title_of(description),
                fields,
                body: description.to_string(),
                fingerprint: None,
                deployment_id: None,
                visit_id: v.visit_id.simple().to_string(),
                reporter: reporter.short()?,
                reporter_member: sees,
                reporter_email: report.email.clone().filter(|e| !e.trim().is_empty()),
                choices,
                context: context_of(&report.context),
                screenshot_node_id: None,
                records: i32::try_from(records.len()).unwrap_or(i32::MAX),
                hold_raw_copy: !raw_records.is_empty(),
                raw_records,
                error_reference: report.error_reference.clone(),
            },
        )
        .await
        .map_err(|e| match e {
            // The report may be stored by now.
            Error::Api(e) if e.code == ErrorCode::Unavailable => {
                Error::Internal(format!("filing a report: {}", e.message))
            }
            e => e,
        })?;
    Ok(AppReportFiled {
        issue_id: sees.then_some(filed.issue.value.node.id.0),
        receipt_token: filed.receipt_token,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_contexts_and_references() {
        assert_eq!(title_of("\n  The cart froze\nthen more"), "The cart froze");
        assert!(title_of(&"x".repeat(500)).chars().count() <= MAX_TITLE + 1);
        let c = context_of(&serde_json::json!({
            "route": "/cart?token=abc#x", "browser": "Firefox", "secret": "no", "screen": 7
        }));
        assert_eq!(
            c,
            serde_json::json!({ "route": "/cart", "browser": "Firefox" })
        );
        assert!(is_error_reference("7K3QX9M2AB"));
        for bad in ["7K3QX9M2A", "7K3QX9M2ABC", "7k3qx9m2ab", "7K3QX9M2AI"] {
            assert!(!is_error_reference(bad), "{bad}");
        }
    }

    fn record(personal: &[&str], raw: Option<&[&str]>) -> VisitRecord {
        VisitRecord {
            log: StoredLog {
                source: crate::telemetry::SourceIdentity {
                    tenant: crate::TenantId::new(),
                    app: crate::NodeId::new(),
                    deployment: uuid::Uuid::now_v7(),
                    environment: Environment::Live,
                },
                time: crate::now(),
                severity: crate::telemetry::Severity::Error,
                template: None,
                text: None,
                fields: vec![],
                attributes: vec![],
            },
            raw: raw.map(|f| RecordId {
                id: uuid::Uuid::now_v7(),
                time: crate::now(),
                trace_id: None,
                available_fields: f.iter().map(|s| s.to_string()).collect(),
            }),
            personal: personal.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn include_needs_a_raw_copy_and_unknown_fields_are_dropped() {
        let records = [
            record(&["customer", "phone"], Some(&["fields[0].customer"])),
            record(&["street"], None),
        ];
        let req: BTreeMap<String, String> = [
            ("*", "include"),
            ("phone", "remove"),
            ("someone_else", "include"),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
        let c = choices_of(&req, &records, true).unwrap();
        assert_eq!(c.get("customer"), Some(&FieldChoice::Include));
        assert_eq!(c.get("phone"), Some(&FieldChoice::Remove));
        // No raw copy for this field: include becomes pseudonymise.
        assert_eq!(c.get("street"), Some(&FieldChoice::Pseudonymise));
        // A field that was not offered is never stored.
        assert!(!c.contains_key("someone_else"));
        // Without a raw copy of the app, include is never kept.
        let c = choices_of(&req, &records, false).unwrap();
        assert_eq!(c.get("customer"), Some(&FieldChoice::Pseudonymise));
        // A bad choice is refused.
        let bad: BTreeMap<String, String> = [("customer".to_string(), "show".to_string())].into();
        assert!(choices_of(&bad, &records, true).is_err());
        // The default is pseudonymise.
        let c = choices_of(&BTreeMap::new(), &records, true).unwrap();
        assert!(c.values().all(|c| *c == FieldChoice::Pseudonymise));
    }
}
