//! The raw copies of O-3b behind the issue border of card X-2 ([`crate::issues::reports::RawCopy`]).
//!
//! The only way out of the encrypted raw copies is the reporter's consent on an issue: the
//! reveal of `crate::issues` calls [`RawCopies`] through this border, and
//! `RawCopies::reveal_into_issue` is crate-private (backlog T-173). The pseudonym of a revealed
//! value is the one of the app's live telemetry key, so an agent sees the same pseudonym as in
//! the app's logs.

use super::raw_copy::{RawCopies, RecordId};
use super::{AttrValue, app_telemetry_key};
use crate::Result;
use crate::error::Error;
use crate::issues::reports::{RawCopy, ReportRawCopy, RevealedEntry};
use crate::privacy::{HmacPseudonymizer, Pseudonymizer, SqlValue};
use async_trait::async_trait;
use serde_json::Value;
use std::collections::BTreeMap;
use time::OffsetDateTime;

/// The JSON form of a decrypted value (`TelemetryValue`), and its pseudonym.
fn entry(p: &HmacPseudonymizer, value: &AttrValue) -> RevealedEntry {
    let (json, pseudonym) = match value {
        AttrValue::Str(s) => (Value::String(s.clone()), p.pseudonym(&SqlValue::Text(s))),
        AttrValue::Int(i) => (Value::from(*i), p.pseudonym(&SqlValue::Int(*i))),
        AttrValue::Float(f) => (
            serde_json::Number::from_f64(*f).map_or(Value::Null, Value::Number),
            p.pseudonym(&SqlValue::Float8(*f)),
        ),
        AttrValue::Bool(b) => (Value::Bool(*b), p.pseudonym(&SqlValue::Bool(*b))),
    };
    RevealedEntry {
        value: json,
        pseudonym,
    }
}

/// The records that carry at least one of `fields`, each with the fields it carries. O-3b fails
/// a whole call when one record lacks a requested field, so each record is asked only for its
/// own fields.
fn per_record<'a>(records: &'a [RecordId], fields: &[String]) -> Vec<(&'a RecordId, Vec<String>)> {
    records
        .iter()
        .filter_map(|r| {
            let own: Vec<String> = fields
                .iter()
                .filter(|f| r.available_fields.contains(f))
                .cloned()
                .collect();
            (!own.is_empty()).then_some((r, own))
        })
        .collect()
}

fn is_gone(e: &Error) -> bool {
    matches!(e, Error::Api(a) if a.hint.as_deref() == Some("raw_copy_gone"))
}

#[async_trait]
impl RawCopy for RawCopies {
    async fn hold(&self, r: &ReportRawCopy, until: Option<OffsetDateTime>) -> Result<()> {
        self.hold_raw_copy_at(r.tenant, r.app, r.visit, until, r.generation)
            .await
    }

    async fn exists(&self, r: &ReportRawCopy) -> Result<bool> {
        if r.records.is_empty() {
            return Ok(false);
        }
        // No field is asked for: O-3b still finds every record and unwraps its day key, so this
        // answers "can the values still be decrypted" without decrypting any.
        match self
            .reveal_into_issue(r.tenant, r.app, &r.subject, &r.records, &[])
            .await
        {
            Ok(_) => Ok(true),
            Err(e) if is_gone(&e) => Ok(false),
            Err(e) => Err(e),
        }
    }

    async fn reveal(
        &self,
        r: &ReportRawCopy,
        fields: &[String],
    ) -> Result<BTreeMap<String, Vec<RevealedEntry>>> {
        let key = self.keys.tenant_key(r.tenant).await?;
        let p = HmacPseudonymizer::new(app_telemetry_key(&key, r.app));
        let mut out: BTreeMap<String, Vec<RevealedEntry>> = BTreeMap::new();
        for (record, own) in per_record(&r.records, fields) {
            let opened = self
                .reveal_into_issue(
                    r.tenant,
                    r.app,
                    &r.subject,
                    std::slice::from_ref(record),
                    &own,
                )
                .await?;
            for values in opened.into_values() {
                for (field, value) in values {
                    out.entry(field).or_default().push(entry(&p, &value));
                }
            }
        }
        Ok(out)
    }
}
