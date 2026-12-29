//! Group live errors under the authenticated app. All admissions for the same app
//! share its monitoring lock across replicas. Counts are provider state.

use super::store::{IssueRow, VersionWrite, is_changed};
use super::{IssueContent, IssueService, IssueSource, IssueStatus, PlatformIssue};
use crate::actor::{Actor, Context, PrincipalKind, PrincipalRef};
use crate::error::{Error, Result};
use crate::ids::{NodeId, PrincipalId};
use crate::telemetry::SourceIdentity;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use time::OffsetDateTime;
use uuid::Uuid;

pub const BROWSER_CAP: usize = 20;
pub const PUBLISH_THRESHOLD: i64 = 5;
/// The most new error groups one ingest batch may file. The app's admission lock is held while
/// they are filed (one node, version and journal write each), so a batch of thousands of
/// distinct fatal errors cannot hold it for long; the rest of the batch counts under the
/// app's hourly "more new errors" parent (Kimi review 1, finding 1).
pub const MAX_NEW_GROUPS_PER_BATCH: usize = 32;
/// The most distinct fingerprints one ingest batch routes one by one (one group lookup each,
/// under the app's admission lock). Every further fingerprint of the batch counts under the
/// app's hourly "more new errors" parent without a lookup, also when it has a group of its
/// own (Kimi re-check 2, finding 1). A fingerprint that found no group and could not open one
/// (admission lock not free in time, unmapped frames) counts too.
pub const MAX_ROUTED_PER_BATCH: usize = 256;

/// Overflow parents already looked up in this batch (by fingerprint).
pub(crate) type Parents = std::collections::HashMap<String, IssueRow>;

const MORE_TITLE: &str = "More new errors this hour";

pub(crate) fn more_fp(received: OffsetDateTime) -> String {
    parent_fp(
        'f',
        &format!("more/{}", received.unix_timestamp().div_euclid(3600)),
    )
}

pub type HourlyCounts = BTreeMap<i64, i64>;

/// Entries of the distinct-user sketch of one error group (KMV: the smallest per-issue keyed
/// hashes). Up to this many users the count is exact; past it, an estimate (standard error
/// about 6 %). The sketch is the only trace of the users in the platform database: no
/// pseudonym is stored, the hashes of one person differ between issues, and the size is fixed
/// (review of O-3a, finding 1).
pub const USER_SKETCH: usize = 256;

/// The 63-bit hash of a pseudonym in the sketch of one issue: BLAKE3 keyed by a key derived
/// from the issue's node ID, so the same person has unrelated hashes in two issues.
pub(crate) fn user_hash(node: NodeId, pseudonym: &str) -> i64 {
    let key = blake3::derive_key("ruum.issue.users.v1", node.0.as_bytes());
    let hash = blake3::keyed_hash(&key, pseudonym.as_bytes());
    let mut first = [0u8; 8];
    first.copy_from_slice(&hash.as_bytes()[..8]);
    i64::try_from(u64::from_be_bytes(first) >> 1).expect("63 bits fit")
}

/// Adds the users to the sketch of `node` and returns the new distinct-user count.
pub(crate) fn merge_users(sketch: &mut Vec<i64>, node: NodeId, users: &BTreeSet<String>) -> i32 {
    sketch.extend(users.iter().map(|u| user_hash(node, u)));
    sketch.sort_unstable();
    sketch.dedup();
    sketch.truncate(USER_SKETCH);
    estimate_users(sketch)
}

/// The distinct-user count of a sketch: exact below [`USER_SKETCH`] entries, else the KMV
/// estimate `(k - 1) / (k-th smallest hash as a fraction of the hash range)`.
pub(crate) fn estimate_users(sketch: &[i64]) -> i32 {
    if sketch.len() < USER_SKETCH {
        return i32::try_from(sketch.len()).unwrap_or(i32::MAX);
    }
    let kth = sketch[USER_SKETCH - 1].max(1) as f64;
    let estimate = (USER_SKETCH as f64 - 1.0) * (i64::MAX as f64) / kth;
    estimate.min(f64::from(i32::MAX)) as i32
}

pub(crate) fn merge_hours(hours: &mut HourlyCounts, add: &HourlyCounts, now: OffsetDateTime) {
    let hour = now.unix_timestamp().div_euclid(3600);
    hours.retain(|h, _| (hour - 23..=hour).contains(h));
    for (h, n) in add.range(hour - 23..=hour) {
        *hours.entry(*h).or_default() += n;
    }
}

#[derive(Clone)]
pub struct Counts {
    pub n: i64,
    pub first: OffsetDateTime,
    pub last: OffsetDateTime,
    pub version: Option<Uuid>,
    pub users: BTreeSet<String>,
    pub hours: HourlyCounts,
}

impl Counts {
    pub(crate) fn merge(&mut self, other: Self) {
        self.n += other.n;
        if other.first < self.first {
            self.first = other.first;
            self.version = other.version;
        }
        self.last = self.last.max(other.last);
        self.users.extend(other.users);
        merge_hours(&mut self.hours, &other.hours, crate::now());
    }
}

pub(crate) struct Group<'a> {
    pub fp: &'a str,
    pub title: &'a str,
    pub kind: &'a str,
    pub template: &'a str,
    pub location: Option<String>,
    pub browser: bool,
}

pub(crate) struct Target {
    pub node: NodeId,
    /// Whether this call filed a new group (it counts against
    /// [`MAX_NEW_GROUPS_PER_BATCH`]).
    pub created: bool,
    pub fingerprint: String,
    pub publish: Option<String>,
}

fn app_context(id: &SourceIdentity) -> Context {
    Context {
        tenant: id.tenant,
        actor: Actor {
            actor: PrincipalRef {
                kind: PrincipalKind::App,
                id: PrincipalId(id.app.0),
            },
            on_behalf_of: None,
        },
        scope: None,
        idempotency_key: None,
    }
}

pub(crate) fn parent_fp(prefix: char, key: &str) -> String {
    let digest = blake3::hash(key.as_bytes()).to_hex();
    format!("{prefix}{}", &digest.as_str()[..31])
}

impl IssueService {
    async fn file_group(
        &self,
        s: &crate::Services,
        id: &SourceIdentity,
        group: &Group<'_>,
        deployment: Option<Uuid>,
        parent: Option<NodeId>,
        wrote: &mut bool,
    ) -> Result<IssueRow> {
        let folder = self
            .store()
            .monitoring_folder(id.tenant, id.app)
            .await?
            .ok_or_else(|| Error::not_found("app"))?;
        let mut fields = Map::new();
        fields.insert("error_type".into(), Value::from(group.kind));
        fields.insert("message_template".into(), Value::from(group.template));
        fields.insert("environment".into(), Value::from("live"));
        fields.insert("app_version".into(), Value::from(id.deployment.to_string()));
        if let Some(location) = &group.location {
            fields.insert("where".into(), Value::from(location.clone()));
        }
        *wrote = true;
        let issue = self
            .file_platform_issue(
                s,
                id.tenant,
                id.app,
                PlatformIssue {
                    parent_id: folder,
                    source: IssueSource::Monitoring,
                    template_id: "gallery:issue-error".into(),
                    title: group.title.into(),
                    fields,
                    body: String::new(),
                    fingerprint: Some(group.fp.into()),
                    parent_issue_id: parent.map(|n| n.0),
                    deployment_id: deployment,
                    error_reference: None,
                },
            )
            .await?;
        self.store()
            .get(id.tenant, issue.value.node.id)
            .await?
            .ok_or_else(super::store::not_ready)
    }

    async fn parent(
        &self,
        s: &crate::Services,
        id: &SourceIdentity,
        fp: &str,
        title: &str,
        deployment: Option<Uuid>,
        wrote: &mut bool,
    ) -> Result<IssueRow> {
        if let Some(row) = self.store().error_group(id.tenant, id.app, fp).await? {
            return Ok(row);
        }
        self.file_group(
            s,
            id,
            &Group {
                fp,
                title,
                kind: "ErrorGroup",
                template: "",
                location: None,
                browser: false,
            },
            deployment,
            None,
            wrote,
        )
        .await
    }

    async fn cached_parent(
        &self,
        s: &crate::Services,
        id: &SourceIdentity,
        parents: &mut Parents,
        fp: &str,
        title: &str,
        wrote: &mut bool,
    ) -> Result<IssueRow> {
        if let Some(row) = parents.get(fp) {
            return Ok(row.clone());
        }
        let row = self.parent(s, id, fp, title, None, wrote).await?;
        parents.insert(fp.to_owned(), row.clone());
        Ok(row)
    }

    /// The app's hourly "more new errors" parent as a target, for the fingerprints of a batch
    /// past [`MAX_ROUTED_PER_BATCH`]. The caller holds the app's admission lock.
    pub(crate) async fn more_errors(
        &self,
        s: &crate::Services,
        id: &SourceIdentity,
        received: OffsetDateTime,
        parents: &mut Parents,
        wrote: &mut bool,
    ) -> Result<Target> {
        let row = self
            .cached_parent(s, id, parents, &more_fp(received), MORE_TITLE, wrote)
            .await?;
        if row.status == IssueStatus::Closed {
            self.edit_group(
                s,
                &app_context(id),
                row.node_id,
                None,
                Some(received),
                wrote,
            )
            .await?;
        }
        Ok(Target {
            node: row.node_id,
            created: false,
            fingerprint: row.fingerprint.ok_or_else(super::store::not_ready)?,
            publish: None,
        })
    }

    /// The caller serializes admission for this app, unless `known` is the group of the
    /// fingerprint, which the caller read without the lock: a known group needs no admission
    /// (a regression re-reads the head and retries in [`Self::edit_group`]). The hour and
    /// publish window use receipt time, so an untrusted browser clock cannot spend another
    /// hour's budget.
    ///
    /// `wrote` becomes true before the first write that this tries, not after it: a write can be
    /// stored although its answer is an error (a read after the commit, a lost connection).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn route_error(
        &self,
        s: &crate::Services,
        id: &SourceIdentity,
        g: &Group<'_>,
        received: OffsetDateTime,
        published: Option<OffsetDateTime>,
        allow_new: bool,
        parents: &mut Parents,
        known: Option<IssueRow>,
        wrote: &mut bool,
    ) -> Result<Target> {
        let st = self.store();
        let ctx = app_context(id);
        let mut publish = None;
        let mut created = false;
        let hour = received.unix_timestamp().div_euclid(3600);
        let window =
            published.is_some_and(|p| received >= p && received < p + time::Duration::minutes(10));
        let deployment_fp = parent_fp('e', &id.deployment.to_string());
        let known = match known {
            Some(row) => Some(row),
            None => st.error_group(id.tenant, id.app, g.fp).await?,
        };
        let in_budget = if g.browser && allow_new && known.is_none() {
            *wrote = true;
            st.browser_slot(id.tenant, id.app, hour, g.fp).await?
        } else {
            true
        };
        let row = if let Some(row) = known {
            row
        } else if !allow_new {
            self.cached_parent(s, id, parents, &more_fp(received), MORE_TITLE, wrote)
                .await?
        } else if !in_budget {
            let fp = parent_fp('f', &hour.to_string());
            self.cached_parent(
                s,
                id,
                parents,
                &fp,
                "Additional browser errors this hour",
                wrote,
            )
            .await?
        } else {
            let parent = if window {
                let children = st
                    .publish_children(id.tenant, id.app, id.deployment, PUBLISH_THRESHOLD)
                    .await?;
                let existing = st.error_group(id.tenant, id.app, &deployment_fp).await?;
                let parent = match existing {
                    Some(p) => Some(p),
                    None if children.len() as i64 >= PUBLISH_THRESHOLD => Some(
                        self.parent(
                            s,
                            id,
                            &deployment_fp,
                            "New errors after publish",
                            Some(id.deployment),
                            wrote,
                        )
                        .await?,
                    ),
                    None => None,
                };
                if let Some(p) = &parent {
                    for child in children {
                        self.edit_group(s, &ctx, child.node_id, Some(p.node_id), None, wrote)
                            .await?;
                    }
                }
                parent.map(|p| p.node_id)
            } else {
                None
            };
            created = true;
            self.file_group(s, id, g, window.then_some(id.deployment), parent, wrote)
                .await?
        };
        if row.status == IssueStatus::Closed {
            self.edit_group(s, &ctx, row.node_id, None, Some(received), wrote)
                .await?;
        }
        if row.deployment_id == Some(id.deployment) {
            publish = Some(deployment_fp);
        }
        Ok(Target {
            node: row.node_id,
            created,
            fingerprint: row.fingerprint.ok_or_else(super::store::not_ready)?,
            publish,
        })
    }

    /// Re-read the manifest on a concurrent user edit. A delayed batch predating closure
    /// cannot regress the issue. Linking children preserves mute, status and user content.
    async fn edit_group(
        &self,
        s: &crate::Services,
        ctx: &Context,
        node: NodeId,
        parent: Option<NodeId>,
        received: Option<OffsetDateTime>,
        wrote: &mut bool,
    ) -> Result<()> {
        for _ in 0..3 {
            if !self.store().is_live(ctx.tenant, node).await? {
                return Ok(());
            }
            let Some((manifest, head)) = self.store().content(ctx.tenant, node).await? else {
                return Ok(());
            };
            let mut c =
                IssueContent::from_manifest(&manifest).ok_or_else(super::store::not_ready)?;
            let Some(mut row) = self.store().get(ctx.tenant, node).await? else {
                return Ok(());
            };
            let change = if let Some(parent) = parent {
                if c.links.parent_issue_id == Some(parent.0) {
                    return Ok(());
                }
                c.links.parent_issue_id = Some(parent.0);
                None
            } else if c.status == IssueStatus::Closed && received >= row.closed_at {
                c.status = IssueStatus::Regressed;
                Some((IssueStatus::Closed, IssueStatus::Regressed, "regressed"))
            } else {
                return Ok(());
            };
            let now = crate::now();
            // A reopen moves the raw copy hold of a report on the issue like a manual reopen
            // (card X-2); monitoring issues rarely have one.
            let report_hold = match change {
                Some((from, to, _)) => {
                    self.plan_report_hold_change(
                        s,
                        ctx.tenant,
                        node,
                        row.app_node_id,
                        from,
                        to,
                        now,
                    )
                    .await?
                }
                None => None,
            };
            let sync_hold = report_hold.is_some();
            row.apply(&c, now);
            let w = VersionWrite {
                node,
                manifest: c.to_manifest()?,
                row,
                expected_head: Some(head),
                if_revision: None,
                status_change: change,
                report_hold,
            };
            *wrote = true;
            match self.store().write_version(ctx, w).await {
                Err(e) if is_changed(&e) => continue,
                Ok(written) => {
                    if sync_hold {
                        self.sync_hold(s, ctx.tenant, node).await;
                    }
                    self.version_ready(s, ctx.tenant, node, written.value, now)
                        .await;
                    return Ok(());
                }
                Err(e) => return Err(e),
            }
        }
        Err(super::store::changed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review of O-3a, finding 1: the sketch has a fixed size, holds no pseudonym, keys its
    /// hashes per issue, counts exactly up to its size and estimates past it.
    #[test]
    fn the_user_sketch_is_bounded_holds_no_pseudonym_and_is_keyed_per_issue() {
        // A fixed issue keeps the estimate deterministic (its standard error is about 6 %).
        let node = NodeId(Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_0001));
        let users: BTreeSet<String> = (0..20_000).map(|i| format!("p_user{i:06}")).collect();
        let mut sketch = Vec::new();
        let small: BTreeSet<String> = users.iter().take(100).cloned().collect();
        assert_eq!(merge_users(&mut sketch, node, &small), 100);
        // Merging the same users again counts nobody twice.
        assert_eq!(merge_users(&mut sketch, node, &small), 100);
        let estimate = merge_users(&mut sketch, node, &users);
        assert_eq!(sketch.len(), USER_SKETCH);
        assert!(
            (16_000..=24_000).contains(&estimate),
            "estimate {estimate} of 20000"
        );
        let stored = format!("{sketch:?}");
        assert!(!stored.contains("p_user"));
        let other = NodeId::new();
        assert_ne!(
            user_hash(node, "p_user000001"),
            user_hash(other, "p_user000001")
        );
        assert!(sketch.iter().all(|h| *h >= 0));
    }
}
