//! Reveal requests and receipts (card X-2, design 9.7 "Asking again later"):
//! `createIssueRevealRequest`, `resolveIssueReceipt`, and `decideIssueReveal` (actor
//! `issue_receipt`).

use super::reports::{FieldChoice, StoredReveal, raw_copy_gone, report_raw_copy};
use super::service::{IssueService, app_edit_required, reads_app_records};
use super::store::{FullReportRow, RevealDecisionWrite, RevealRequestRow};
use super::{IssueStatus, ReportChoice, invalid_at};
use crate::actor::{Actor, Context, require_user_actor};
use crate::authz::{self, Role};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::identity::secret;
use crate::ids::{NodeId, TenantId};
use crate::mailing::IssueRevealFields;
use crate::services::Services;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use time::OffsetDateTime;
use uuid::Uuid;

/// Longest reason text of a reveal request (`CreateRevealRequestRequest.reason`).
pub const MAX_REASON_CHARS: usize = 500;
/// Most fields named in one reveal request or decision.
pub const MAX_REVEAL_FIELDS: usize = 50;
/// Longest field name in a reveal request or decision.
pub const MAX_FIELD_NAME_LEN: usize = 200;

/// Hint when a reveal request asks for a field the reporter refused.
pub const FIELD_REFUSED_HINT: &str = "field_refused";
/// Hint when an open reveal request asks for a field already.
pub const FIELD_ASKED_HINT: &str = "field_already_asked";
/// Hint when a reveal request or decision asks to recover a field the reporter removed.
pub const FIELD_REMOVED_HINT: &str = "field_removed";
/// Hint when a reveal request asks for a field that is already included.
pub const FIELD_ALREADY_INCLUDED_HINT: &str = "field_already_included";
/// Hint when a reveal request targets an issue that is not a user report.
pub const NOT_A_REPORT_HINT: &str = "not_a_report";

/// The `404` of an unknown, expired, or trashed-issue receipt token: one answer for all.
pub fn receipt_not_found() -> Error {
    Error::not_found("issue_receipt")
}

/// `409 conflict`: the reporter refused this field; nobody can ask again.
pub fn field_refused() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "the reporter refused one or more of these fields; they cannot be asked again",
        )
        .with_hint(FIELD_REFUSED_HINT),
    )
}

/// `409 conflict`: an open request asks for this field already; the reporter answers that one.
pub fn field_asked() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "the reporter was asked for one or more of these fields and has not answered yet",
        )
        .with_hint(FIELD_ASKED_HINT),
    )
}

/// One open request per field: refuses `fields` when a request of `open` (the requests of the issue)
/// still waits for the answer about one of them. The stores call it under the lock of the report.
pub(crate) fn check_not_asked(
    open: &[RevealRequestRow],
    fields: &BTreeMap<String, RevealFieldState>,
) -> Result<()> {
    let asked = |r: &RevealRequestRow| {
        r.decided_at.is_none()
            && fields
                .keys()
                .any(|f| r.fields.get(f) == Some(&RevealFieldState::Pending))
    };
    if open.iter().any(asked) {
        return Err(field_asked());
    }
    Ok(())
}

/// `409 conflict`: the reporter removed this field; it cannot be recovered.
pub fn field_removed() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "the reporter removed one or more of these fields; they cannot be recovered",
        )
        .with_hint(FIELD_REMOVED_HINT),
    )
}

/// `409 conflict`: the field is already included in the report.
pub fn field_already_included() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "one or more of these fields are already included in the report",
        )
        .with_hint(FIELD_ALREADY_INCLUDED_HINT),
    )
}

/// Hint when another decision on the same receipt came in while this one decrypted.
pub const DECISION_CHANGED_HINT: &str = "decision_changed";

/// `409 conflict`: another decision came in since this one read the receipt; nothing of this
/// one is stored (an older allow never undoes a newer refusal).
pub fn decision_changed() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "another decision on this receipt came in; read the receipt again",
        )
        .with_hint(DECISION_CHANGED_HINT),
    )
}

/// `409 conflict`: the issue is not a user report.
pub fn not_a_report() -> Error {
    Error::Api(
        ApiError::new(ErrorCode::Conflict, "this issue is not a user report")
            .with_hint(NOT_A_REPORT_HINT),
    )
}

/// `CreateRevealRequestRequest`.
#[derive(Clone, Debug, Deserialize)]
pub struct CreateRevealRequest {
    pub fields: Vec<String>,
    pub reason: String,
}

/// Per-field state inside a reveal request (`RevealRequest.fields[*].state`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevealFieldState {
    Pending,
    Allowed,
    Refused,
}

/// One field entry of a reveal request (`RevealRequest.fields[*]`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevealField {
    pub field: String,
    pub state: RevealFieldState,
}

/// `RevealRequest` (the response of `createIssueRevealRequest`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RevealRequestView {
    pub id: Uuid,
    pub issue_id: NodeId,
    pub fields: Vec<RevealField>,
    pub reason: String,
    pub requested_by: Actor,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// One open reveal request as shown on a reporter's receipt (`IssueReceipt.reveal_requests[*]`).
/// Names no requester, no issue ID, and no tenant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ReceiptRevealRequest {
    pub id: Uuid,
    pub fields: Vec<RevealField>,
    pub reason: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// `IssueReceipt` (the response of `resolveIssueReceipt` and `decideIssueReveal`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct IssueReceiptView {
    /// Reporter-authored title only (never later edits by others). Untrusted text.
    pub issue_title: String,
    pub status: IssueStatus,
    pub choices: Vec<ReportChoice>,
    pub reveal_requests: Vec<ReceiptRevealRequest>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub raw_copy_until: Option<OffsetDateTime>,
}

/// `IssueReceiptToken` (the body of `resolveIssueReceipt`). Redacts the token in `Debug`.
#[derive(Clone, Deserialize)]
pub struct ResolveReceipt {
    pub token: String,
}

impl std::fmt::Debug for ResolveReceipt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolveReceipt")
            .field("token", &"[redacted]")
            .finish()
    }
}

/// Reporter decision for one field (`DecideIssueRevealRequest.fields[*].choice`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevealChoice {
    Allow,
    Refuse,
}

/// One per-field choice in `DecideIssueRevealRequest`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct FieldDecision {
    pub field: String,
    pub choice: RevealChoice,
}

/// `DecideIssueRevealRequest` (the body of `decideIssueReveal`). Redacts the token in `Debug`.
#[derive(Clone, Deserialize)]
pub struct DecideIssueReveal {
    pub token: String,
    #[serde(default)]
    pub request_id: Option<Uuid>,
    pub fields: Vec<FieldDecision>,
}

impl std::fmt::Debug for DecideIssueReveal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecideIssueReveal")
            .field("token", &"[redacted]")
            .field("request_id", &self.request_id)
            .field("fields", &self.fields)
            .finish()
    }
}

/// The `data` of `issue.reveal_requested`: request ID and field names only, never values or
/// reason (`contracts/events/issue.reveal_requested.schema.json`).
pub fn reveal_requested_data(request_id: Uuid, fields: &[String]) -> Value {
    json!({
        "request_id": request_id,
        "fields": fields,
    })
}

/// The `data` of `issue.reveal_decided`: request ID, field names and choices only, NEVER values
/// (`contracts/events/issue.reveal_decided.schema.json`).
pub fn reveal_decided_data(
    request_id: Option<Uuid>,
    allowed: &[String],
    refused: &[String],
) -> Value {
    json!({
        "request_id": request_id,
        "allowed": allowed,
        "refused": refused,
    })
}

/// A token outside the contract's length (20 to 200) gets the same `404` as an unknown one, so
/// nothing about stored tokens shows.
fn check_token(token: &str) -> Result<()> {
    if (20..=200).contains(&token.len()) {
        Ok(())
    } else {
        Err(receipt_not_found())
    }
}

fn check_reason(reason: &str) -> Result<String> {
    let trimmed = reason.trim();
    let len = trimmed.chars().count();
    if len == 0 || len > MAX_REASON_CHARS {
        return Err(invalid_at("reason is 1 to 500 characters", "/reason"));
    }
    Ok(trimmed.to_string())
}

fn check_field_names(fields: &[String]) -> Result<Vec<String>> {
    if fields.is_empty() || fields.len() > MAX_REVEAL_FIELDS {
        return Err(invalid_at("fields must have 1 to 50 entries", "/fields"));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(fields.len());
    for f in fields {
        if f.is_empty() || f.len() > MAX_FIELD_NAME_LEN {
            return Err(invalid_at(
                "each field name is 1 to 200 characters",
                "/fields",
            ));
        }
        if !seen.insert(f.as_str()) {
            return Err(invalid_at("duplicate field name in fields", "/fields"));
        }
        out.push(f.clone());
    }
    Ok(out)
}

fn sorted_fields(map: &BTreeMap<String, RevealFieldState>) -> Vec<RevealField> {
    map.iter()
        .map(|(f, s)| RevealField {
            field: f.clone(),
            state: *s,
        })
        .collect()
}

fn choices_view(choices: &Value) -> Vec<ReportChoice> {
    let mut out: Vec<ReportChoice> = choices
        .as_object()
        .map(|m| {
            m.iter()
                .filter_map(|(f, c)| {
                    c.as_str().map(|c| ReportChoice {
                        field: f.clone(),
                        choice: c.to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort_by(|a, b| a.field.cmp(&b.field));
    out
}

/// Validates a reveal request against a report row (used by both the service and the stores
/// inside their transaction to prevent TOCTOU races).
pub(crate) fn check_reveal_request_against_report(
    report: &FullReportRow,
    fields: &[String],
    now: OffsetDateTime,
) -> Result<()> {
    let choices = report.choices.as_object();
    for f in fields {
        let Some(choice_str) = choices.and_then(|m| m.get(f)).and_then(Value::as_str) else {
            return Err(invalid_at(
                "every field must be a personal field of the report",
                "/fields",
            ));
        };
        if report.refused_fields.iter().any(|r| r == f) {
            return Err(field_refused());
        }
        match FieldChoice::parse(choice_str) {
            Some(FieldChoice::Remove) => return Err(field_removed()),
            Some(FieldChoice::Include) => return Err(field_already_included()),
            Some(FieldChoice::Pseudonymise) => {}
            None => {
                return Err(invalid_at(
                    "every field must be a personal field of the report",
                    "/fields",
                ));
            }
        }
    }
    let held = report.raw_copy_hold_until.is_some_and(|t| t > now);
    if !held {
        return Err(raw_copy_gone());
    }
    Ok(())
}

impl IssueService {
    /// Builds [`IssueReceiptView`] for `(tenant, issue_id)` at `now`.
    async fn build_receipt(
        &self,
        tenant: TenantId,
        issue_id: NodeId,
        now: OffsetDateTime,
    ) -> Result<IssueReceiptView> {
        let issue = self
            .store()
            .get(tenant, issue_id)
            .await?
            .ok_or_else(receipt_not_found)?;
        let report = self
            .store()
            .report_full(tenant, issue_id)
            .await?
            .ok_or_else(receipt_not_found)?;
        let requests = self.store().list_reveal_requests(tenant, issue_id).await?;
        let open_requests: Vec<ReceiptRevealRequest> = requests
            .into_iter()
            .filter(|r| r.decided_at.is_none())
            .map(|r| ReceiptRevealRequest {
                id: r.id,
                fields: sorted_fields(&r.fields),
                reason: r.reason,
                created_at: r.created_at,
            })
            .collect();
        let raw_copy_until = report.raw_copy_hold_until.filter(|t| *t > now);
        Ok(IssueReceiptView {
            issue_title: report.report_title,
            status: issue.status,
            choices: choices_view(&report.choices),
            reveal_requests: open_requests,
            raw_copy_until,
        })
    }

    /// `createIssueRevealRequest`: users only (`403 user_required` for agents and share links),
    /// needs `edit` on the issue and on its app, asks the reporter to reveal named `personal` fields of the
    /// attached records with a reason (1..=500 chars). Refused fields cannot be asked again
    /// (`409 conflict`), and neither can a field that an open request asks for (hint
    /// `field_already_asked`). At most `mailing::REVEAL_REQUEST_PER_USER` requests per person and
    /// `REVEAL_REQUEST_PER_TENANT` per space in an hour (`429`). Possible only while the raw copy exists (`409 conflict`, hint
    /// `raw_copy_gone`). Writes `issue.reveal_requested` and emails the reporter via the mail
    /// outbox when they left an address.
    pub async fn create_reveal_request(
        &self,
        s: &Services,
        ctx: &Context,
        issue_id: NodeId,
        req: CreateRevealRequest,
    ) -> Result<RevealRequestView> {
        let user = require_user_actor(ctx)?;
        self.issue_node(s, ctx, issue_id).await?;
        authz::require(&*s.authz, &*s.nodes, ctx, issue_id, Role::Edit).await?;

        let fields = check_field_names(&req.fields)?;
        let reason = check_reason(&req.reason)?;

        let issue = self
            .store()
            .get(ctx.tenant, issue_id)
            .await?
            .ok_or_else(super::store::not_ready)?;
        // The answer would show values that the app recorded, so asking needs what reading the
        // masked records needs (card PRIV-1, finding PV-5).
        if !reads_app_records(s, ctx, issue.app_node_id).await? {
            return Err(app_edit_required("asking the reporter for values"));
        }
        let report = self
            .store()
            .report_full(ctx.tenant, issue_id)
            .await?
            .ok_or_else(not_a_report)?;

        let now = crate::now();
        check_reveal_request_against_report(&report, &fields, now)?;

        let Some(raw) = report_raw_copy(ctx.tenant, issue.app_node_id, &report) else {
            return Err(raw_copy_gone());
        };
        if !self.raw_copy(s).exists(&raw).await? {
            return Err(raw_copy_gone());
        }

        let mail = match report.reporter_email.as_deref() {
            Some(email)
                if report
                    .reporter_email_delete_at
                    .is_none_or(|del_at| del_at > now) =>
            {
                let app_name = match issue.app_node_id {
                    Some(app_id) => self
                        .store()
                        .app_name(ctx.tenant, app_id)
                        .await?
                        .unwrap_or_else(|| "your app".to_string()),
                    None => "your app".to_string(),
                };
                Some((
                    email.to_string(),
                    IssueRevealFields {
                        app_name,
                        fields: fields.clone(),
                        reason: reason.clone(),
                    },
                ))
            }
            _ => None,
        };

        let field_map: BTreeMap<String, RevealFieldState> = fields
            .iter()
            .map(|f| (f.clone(), RevealFieldState::Pending))
            .collect();
        let row = RevealRequestRow {
            tenant_id: ctx.tenant,
            id: Uuid::now_v7(),
            issue_node_id: issue_id,
            fields: field_map,
            reason,
            requested_by: user,
            created_at: now,
            decided_at: None,
        };
        let queued = self
            .store()
            .create_reveal_request(ctx, &row, mail.clone())
            .await?;
        if !queued
            && let Some((to, mail_fields)) = mail
            && let Some(mailer) = self.mailer()
            && let Err(e) = mailer.send(mail_fields.render(&to)).await
        {
            tracing::warn!(
                tenant = %ctx.tenant,
                issue = %issue_id,
                error = %e,
                "sending in-memory reveal-request email failed"
            );
        }

        Ok(RevealRequestView {
            id: row.id,
            issue_id,
            fields: sorted_fields(&row.fields),
            reason: row.reason,
            requested_by: Actor::user(user),
            created_at: row.created_at,
        })
    }

    /// `resolveIssueReceipt`: public; hashes the token with SHA-256 and looks up the report via
    /// the narrow system lookup. Unknown, expired, and trashed-issue tokens all answer `404` on
    /// the same code path.
    pub async fn resolve_receipt(&self, token: &str) -> Result<IssueReceiptView> {
        let now = crate::now();
        check_token(token)?;
        let hash = secret::sha256(token);
        let (tenant, issue_id) = self
            .store()
            .lookup_receipt(&hash, now)
            .await?
            .ok_or_else(receipt_not_found)?;
        self.build_receipt(tenant, issue_id, now).await
    }

    /// `decideIssueReveal`: public; the receipt token is the credential, and the journal actor is
    /// `{kind: issue_receipt, id: issue_node}`. Allows or refuses fields (and supports "allow
    /// after all" while the raw copy exists). Allowed fields are decrypted through
    /// [`super::reports::RawCopy::reveal`] into this issue's report only. Writes
    /// `issue.reveal_decided` with field names and choices only, never values.
    pub async fn decide_reveal(
        &self,
        s: &Services,
        req: DecideIssueReveal,
    ) -> Result<IssueReceiptView> {
        let now = crate::now();
        check_token(&req.token)?;
        let hash = secret::sha256(&req.token);
        let (tenant, issue_id) = self
            .store()
            .lookup_receipt(&hash, now)
            .await?
            .ok_or_else(receipt_not_found)?;

        if req.fields.is_empty() || req.fields.len() > MAX_REVEAL_FIELDS {
            return Err(invalid_at("fields must have 1 to 50 entries", "/fields"));
        }
        let mut seen = BTreeSet::new();
        let mut allowed = Vec::new();
        let mut refused = Vec::new();
        for d in &req.fields {
            if d.field.is_empty() || d.field.len() > MAX_FIELD_NAME_LEN {
                return Err(invalid_at(
                    "each field name is 1 to 200 characters",
                    "/fields",
                ));
            }
            if !seen.insert(d.field.as_str()) {
                return Err(invalid_at("duplicate field name in fields", "/fields"));
            }
            match d.choice {
                RevealChoice::Allow => allowed.push(d.field.clone()),
                RevealChoice::Refuse => refused.push(d.field.clone()),
            }
        }
        allowed.sort();
        refused.sort();

        let issue = self
            .store()
            .get(tenant, issue_id)
            .await?
            .ok_or_else(receipt_not_found)?;
        let report = self
            .store()
            .report_full(tenant, issue_id)
            .await?
            .ok_or_else(receipt_not_found)?;

        let choices = report.choices.as_object();
        for d in &req.fields {
            let Some(current) = choices
                .and_then(|m| m.get(&d.field))
                .and_then(Value::as_str)
            else {
                return Err(invalid_at(
                    "every field must be a personal field of the report",
                    "/fields",
                ));
            };
            if d.choice == RevealChoice::Allow
                && FieldChoice::parse(current) == Some(FieldChoice::Remove)
            {
                return Err(field_removed());
            }
        }

        if let Some(rid) = req.request_id {
            let requests = self.store().list_reveal_requests(tenant, issue_id).await?;
            let target = requests
                .iter()
                .find(|r| r.id == rid)
                .ok_or_else(|| Error::not_found("reveal_request"))?;
            for d in &req.fields {
                if !target.fields.contains_key(&d.field) {
                    return Err(invalid_at(
                        "every field must belong to the named reveal request",
                        "/fields",
                    ));
                }
            }
        }

        let mut revealed_entries = BTreeMap::new();
        if !allowed.is_empty() {
            if !report.raw_copy_hold_until.is_some_and(|t| t > now) {
                return Err(raw_copy_gone());
            }
            let raw =
                report_raw_copy(tenant, issue.app_node_id, &report).ok_or_else(raw_copy_gone)?;
            let decrypted = self.raw_copy(s).reveal(&raw, &allowed).await?;
            for (field, entries) in decrypted {
                revealed_entries.insert(field, StoredReveal::from_entries(entries, false));
            }
        }

        self.store()
            .apply_reveal_decision(RevealDecisionWrite {
                tenant,
                issue_node_id: issue_id,
                request_id: req.request_id,
                allowed,
                refused,
                revealed_entries,
                now,
                expected_decision_gen: report.decision_gen,
            })
            .await?;

        self.build_receipt(tenant, issue_id, now).await
    }
}
