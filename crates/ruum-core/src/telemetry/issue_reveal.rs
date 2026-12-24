//! The raw copies of O-3b behind the issue border of card X-2 ([`crate::issues::reports::RawCopy`]).
//!
//! The only way out of the encrypted raw copies is the reporter's consent on an issue: the
//! reveal of `crate::issues` calls [`RawCopies`] through this border, and
//! `RawCopies::reveal_into_issue` is crate-private (backlog T-173). The pseudonym of a revealed
//! value is made with the key of the source that wrote the record ([`source_telemetry_key`]), so
//! an agent sees the same pseudonym as in that record: the live one for a live record, and the
//! preview's own for a record of a preview, which matches no live record (review T-5, PV-9).

use super::raw_copy::{RawCopies, RecordId};
use super::{AttrValue, classify, source_telemetry_key};
use crate::Result;
use crate::error::Error;
use crate::issues::reports::{RawCopy, ReportRawCopy, RevealedEntry};
use crate::privacy::HmacPseudonymizer;
use async_trait::async_trait;
use serde_json::Value;
use std::collections::BTreeMap;
use time::OffsetDateTime;

/// The JSON form of a decrypted value (`TelemetryValue`), and its pseudonym.
fn entry(p: &HmacPseudonymizer, value: &AttrValue) -> RevealedEntry {
    let json = match value {
        AttrValue::Str(s) => Value::String(s.clone()),
        AttrValue::Int(i) => Value::from(*i),
        AttrValue::Float(f) => serde_json::Number::from_f64(*f).map_or(Value::Null, Value::Number),
        AttrValue::Bool(b) => Value::Bool(*b),
    };
    RevealedEntry {
        value: json,
        pseudonym: classify::person_pseudonym(p, value),
    }
}

/// The name of a field in a raw-copy selection path: `fields[0].customer` and
/// `attributes[2].customer` name `customer`; `text` names `text` (card G-4: the report page and
/// the reporter's choices use field names, O-3b keeps paths).
pub(crate) fn path_name(path: &str) -> &str {
    for prefix in ["fields[", "attributes["] {
        if let Some(rest) = path.strip_prefix(prefix)
            && let Some((index, name)) = rest.split_once("].")
            && !index.is_empty()
            && index.bytes().all(|b| b.is_ascii_digit())
        {
            return name;
        }
    }
    path
}

/// The records that carry at least one of `fields`, each with the paths it carries and the
/// requested name of each. A requested field matches a path exactly or by its name
/// ([`path_name`]). O-3b fails a whole call when one record lacks a requested path, so each
/// record is asked only for its own paths.
fn per_record<'a>(
    records: &'a [RecordId],
    fields: &[String],
) -> Vec<(&'a RecordId, Vec<(String, String)>)> {
    records
        .iter()
        .filter_map(|r| {
            let own: Vec<(String, String)> = r
                .available_fields
                .iter()
                .filter_map(|path| {
                    fields
                        .iter()
                        .find(|f| *f == path || f.as_str() == path_name(path))
                        .map(|f| (path.clone(), f.clone()))
                })
                .collect();
            (!own.is_empty()).then_some((r, own))
        })
        .collect()
}

pub(crate) fn is_gone(e: &Error) -> bool {
    matches!(e, Error::Api(a) if a.hint.as_deref() == Some("raw_copy_gone"))
}

#[async_trait]
impl RawCopy for RawCopies {
    async fn hold(&self, r: &ReportRawCopy, until: Option<OffsetDateTime>) -> Result<()> {
        self.hold_raw_copy_at(r.tenant, r.app, &r.subject, r.visit, until, r.generation)
            .await
    }

    async fn hold_matches(
        &self,
        r: &ReportRawCopy,
        until: Option<OffsetDateTime>,
        now: OffsetDateTime,
    ) -> Result<bool> {
        self.days
            .hold_matches(
                r.tenant,
                r.app,
                &r.subject,
                r.visit,
                until,
                r.generation,
                now,
            )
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
        let readable = self.readable(r.tenant).await?;
        let mut out: BTreeMap<String, Vec<RevealedEntry>> = BTreeMap::new();
        for (record, own) in per_record(&r.records, fields) {
            let source = self.source_of(r.tenant, r.app, record).await?;
            let p = HmacPseudonymizer::new(source_telemetry_key(&key, &source));
            let paths: Vec<String> = own.iter().map(|(path, _)| path.clone()).collect();
            let opened = self
                .reveal_readable(
                    &readable,
                    r.tenant,
                    r.app,
                    &r.subject,
                    std::slice::from_ref(record),
                    &paths,
                )
                .await?;
            for values in opened.into_values() {
                for (path, value) in values {
                    let name = own
                        .iter()
                        .find(|(p, _)| *p == path)
                        .map_or(path.clone(), |(_, n)| n.clone());
                    out.entry(name).or_default().push(entry(&p, &value));
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_field_name_matches_its_paths() {
        assert_eq!(path_name("fields[0].customer"), "customer");
        assert_eq!(path_name("attributes[12].a.b"), "a.b");
        assert_eq!(path_name("text"), "text");
        assert_eq!(path_name("fields[x].customer"), "fields[x].customer");
        assert_eq!(path_name("fields[].customer"), "fields[].customer");
        let rec = RecordId {
            id: uuid::Uuid::now_v7(),
            time: crate::now(),
            trace_id: None,
            available_fields: vec!["fields[0].customer".into(), "text".into()],
        };
        let recs = [rec];
        let got = per_record(&recs, &["customer".into(), "phone".into()]);
        assert_eq!(got.len(), 1);
        assert_eq!(
            got[0].1,
            vec![("fields[0].customer".to_string(), "customer".to_string())]
        );
        // An exact path still works (X-2's callers).
        let got = per_record(&recs, &["text".into()]);
        assert_eq!(got[0].1, vec![("text".to_string(), "text".to_string())]);
        assert!(per_record(&recs, &["phone".into()]).is_empty());
    }
}
