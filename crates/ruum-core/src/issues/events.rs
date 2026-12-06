//! The error occurrences of an issue (`listIssueEvents`): the trait [`IssueEvents`] that card
//! O-3a implements from the telemetry store. The in-memory one ([`NoIssueEvents`]) has none.
//!
//! The service checks the rights before the call (`edit` on the issue and on its app) and
//! calls it only for an issue with a fingerprint; an issue without one has an empty page.

use crate::error::Result;
use crate::ids::{NodeId, TenantId};
use crate::paging::{Page, PageRequest};
use async_trait::async_trait;
use serde_json::Value;

/// Reads the recent occurrences of one error group (`IssueEvent` of the contract, newest
/// first), masked by the telemetry classes as for `searchAppLogs`. The items are the JSON of
/// `IssueEvent`; their text is untrusted.
#[async_trait]
pub trait IssueEvents: Send + Sync {
    async fn occurrences(
        &self,
        tenant: TenantId,
        app: NodeId,
        fingerprint: &str,
        page: PageRequest,
    ) -> Result<Page<Value>>;
}

/// No occurrences (until O-3a).
pub struct NoIssueEvents;

#[async_trait]
impl IssueEvents for NoIssueEvents {
    async fn occurrences(
        &self,
        _tenant: TenantId,
        _app: NodeId,
        _fingerprint: &str,
        _page: PageRequest,
    ) -> Result<Page<Value>> {
        Ok(Page::empty())
    }
}
