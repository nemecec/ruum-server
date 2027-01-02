//! Agent activity and undo (`listAgentActivity`, `undoAgent`; design sections 3.4 and 11).
//!
//! Every change of an agent is a journal entry with the agent as `actor`, so "undo everything
//! agent X did since 14:00" reads those entries, newest first, and applies the inverse of each
//! one through the store of its area, as the user who undoes (the undo is a set of new changes by
//! the caller). The table of inverses is [`super::undo_action`]; [`invert`] has one arm per event
//! type.
//!
//! An entry is skipped with a reason:
//! - `irreversible`: the event has no inverse (`node.purged`, `share_link.revoked`), or the data
//!   for it is missing (a first version has no version before it);
//! - `changed_later`: another actor changed the same node after the entry, or the inverse
//!   conflicts with the current state (for example the old name is taken);
//! - `permission_denied`: the caller may not do the inverse.
//!
//! An undo with a large move ([`crate::nodes::large`]) takes one place before its first change and
//! holds it to the end. Without a free place it waits a short time ([`PLACE_WAIT`]) and then fails
//! with `429 rate_limited`, with nothing changed; the limit is never a skip reason.
//!
//! # How an area adds the inverse of a new event type
//!
//! 1. Add the event type to `crate::journal::EventType` and its schema to `contracts/events/`
//!    (a contract change).
//! 2. Add the inverse to [`super::undo_action`] (the table of the `undoAgent` description).
//! 3. Add an arm to [`invert`] that calls the store method of the area with the caller's
//!    context and the data of the entry, and returns the `ChangeInfo` of the write. The store
//!    method does its own permission check; its `permission_denied`, `not_found` and
//!    `scope_exceeded` become the skip reason `permission_denied`, other API errors become
//!    `changed_later`.
//! 4. Add a case to the tests of this module.

use super::{AgentId, UndoItem, UndoReport, UndoRequest, UndoSkipReason, undo_action};
use crate::actor::{Actor, Context, require_user_actor};
use crate::authz::Role;
use crate::error::{Error, ErrorCode, Result};
use crate::ids::{GrantId, NodeId, ShareLinkId, TagId, VersionId};
use crate::journal::{ChangeInfo, EventType, Journal, JournalEntry};
use crate::nodes::large::Admission;
use crate::nodes::{LargeWork, MoveRequest, OnConflict, RestoreRequest};
use crate::services::Services;
use crate::sharing::Grantee;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use time::OffsetDateTime;
use uuid::Uuid;

/// The page size of journal reads.
const READ_PAGE: u32 = 1000;
/// The most entries one undo request handles.
pub const MAX_UNDO_ENTRIES: usize = 1000;

/// How long an undo waits for the place of its large moves.
const PLACE_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
/// How long it waits between two tries.
const PLACE_POLL: std::time::Duration = std::time::Duration::from_millis(500);

/// Entries whose `at` is up to this much older than `since` are read too, as a margin for the
/// clocks of the servers that wrote them (`seq` order and `at` order can differ a little).
const CLOCK_MARGIN_SECONDS: i64 = 300;

/// Reads the journal of `ctx.tenant` after `after` (oldest first).
async fn read_all(
    journal: &dyn Journal,
    ctx: &Context,
    after: Option<i64>,
) -> Result<Vec<JournalEntry>> {
    let mut out = Vec::new();
    let mut after = after;
    loop {
        let page = journal.read(ctx, after, READ_PAGE).await?;
        let Some(last) = page.items.last().map(|e| e.seq) else {
            break;
        };
        let more = page.next_cursor.is_some();
        out.extend(page.items);
        if !more {
            break;
        }
        after = Some(last);
    }
    Ok(out)
}

/// The `after` cursor from which the journal holds every entry at or after `since` (less the
/// clock margin): a binary search over `seq` with reads of one entry, so an undo or an activity
/// read does not read the history before `since`. `None` reads from the start.
async fn after_for_time(
    journal: &dyn Journal,
    ctx: &Context,
    since: OffsetDateTime,
) -> Result<Option<i64>> {
    let since = since - time::Duration::seconds(CLOCK_MARGIN_SECONDS);
    // Invariant: every entry with seq <= lo is before `since`; the first entry after hi is not.
    let mut lo: i64 = 0;
    let mut hi: i64 = journal.latest_seq(ctx).await?;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let page = match journal.read(ctx, Some(mid), 1).await {
            Ok(page) => page,
            // The retention deleted the entries up to here (card ERASE-1), so they are older.
            Err(Error::Api(a)) if a.code == ErrorCode::CursorExpired => {
                lo = mid + 1;
                continue;
            }
            Err(e) => return Err(e),
        };
        match page.items.first() {
            Some(e) if e.at < since => lo = e.seq,
            _ => hi = mid,
        }
    }
    Ok((lo > 0).then_some(lo))
}

/// The journal entries where `agent` is the actor, newest first, between `since` and `until`.
pub async fn entries_of(
    journal: &dyn Journal,
    ctx: &Context,
    agent: AgentId,
    since: Option<OffsetDateTime>,
    until: Option<OffsetDateTime>,
) -> Result<Vec<JournalEntry>> {
    let after = match since {
        Some(t) => after_for_time(journal, ctx, t).await?,
        None => None,
    };
    let mut v: Vec<JournalEntry> = read_all(journal, ctx, after)
        .await?
        .into_iter()
        .filter(|e| e.actor.actor.id.0 == agent.0)
        .filter(|e| since.is_none_or(|s| e.at >= s))
        .filter(|e| until.is_none_or(|u| e.at <= u))
        .collect();
    v.sort_by_key(|e| std::cmp::Reverse(e.seq));
    Ok(v)
}

/// The entries of `agent` that `req` asks for, newest first.
fn picked<'a>(all: &'a [JournalEntry], agent: AgentId, req: &UndoRequest) -> Vec<&'a JournalEntry> {
    let mut entries: Vec<&JournalEntry> = all
        .iter()
        .filter(|e| e.actor.actor.id.0 == agent.0)
        .filter(|e| match &req.seqs {
            Some(seqs) => seqs.contains(&e.seq),
            None => req.since.is_none_or(|s| e.at >= s) && req.until.is_none_or(|u| e.at <= u),
        })
        .collect();
    entries.sort_by_key(|e| std::cmp::Reverse(e.seq));
    entries.truncate(MAX_UNDO_ENTRIES);
    entries
}

/// The entries of other actors per node, oldest first, for `changed_later`.
struct Others(HashMap<NodeId, Vec<(i64, Actor)>>);

impl Others {
    fn new(all: &[JournalEntry], agent: AgentId) -> Self {
        let mut others: HashMap<NodeId, Vec<(i64, Actor)>> = HashMap::new();
        for e in all {
            if let Some(n) = e.node_id
                && e.actor.actor.id.0 != agent.0
            {
                others.entry(n).or_default().push((e.seq, e.actor));
            }
        }
        others.values_mut().for_each(|v| v.sort_by_key(|x| x.0));
        Self(others)
    }

    /// The first change of the node of `e` by another actor after `e` (C-11).
    fn first_after(&self, e: &JournalEntry) -> Option<Actor> {
        let v = self.0.get(&e.node_id?)?;
        let i = v.partition_point(|x| x.0 <= e.seq);
        v.get(i).map(|x| x.1)
    }
}

/// The nodes of `entries` that the caller may see now.
async fn visible_of(
    s: &Services,
    ctx: &Context,
    entries: &[&JournalEntry],
) -> Result<HashSet<NodeId>> {
    let mut nodes: Vec<NodeId> = entries.iter().filter_map(|e| e.node_id).collect();
    nodes.sort_unstable();
    nodes.dedup();
    if nodes.is_empty() {
        return Ok(HashSet::new());
    }
    let objects: Vec<_> = nodes
        .iter()
        .copied()
        .map(crate::authz::ObjectRef::node)
        .collect();
    let sees =
        crate::authz::own_view_bulk(s.authz.as_ref(), &crate::authz::subject_of(ctx), &objects)
            .await?;
    Ok(nodes
        .into_iter()
        .zip(sees)
        .filter_map(|(id, ok)| ok.then_some(id))
        .collect())
}

/// The place for the moves that undo `entries`, before anything is changed: one for all, because
/// they run one after another. `429 rate_limited` when there is none within [`PLACE_WAIT`]. Also
/// says whether it waited.
async fn place_for<'a>(
    s: &Services,
    ctx: &Context,
    entries: impl Iterator<Item = &'a JournalEntry>,
) -> Result<(Admission, bool)> {
    let until = tokio::time::Instant::now() + PLACE_WAIT;
    let mut waited = false;
    let mut seen = HashSet::new();
    for e in entries.filter(|e| e.event == EventType::NodeMoved) {
        let same_folder = e.data["old_parent_id"] == e.data["new_parent_id"];
        let Some(node) = e.node_id.filter(|n| !same_folder && seen.insert(*n)) else {
            continue;
        };
        loop {
            match s.nodes.admit(ctx, node, LargeWork::Move).await {
                Ok(held) if held.is_large() => return Ok((held, waited)),
                Ok(_) => break,
                Err(Error::Api(a)) if a.code == ErrorCode::RateLimited => {
                    if tokio::time::Instant::now() + PLACE_POLL > until {
                        return Err(Error::Api(a));
                    }
                    waited = true;
                    tokio::time::sleep(PLACE_POLL).await;
                }
                // The inverse of this entry fails too, and the report says why.
                Err(Error::Api(_)) => break,
                Err(other) => return Err(other),
            }
        }
    }
    // The undo itself can bring links back into a folder that it moves later.
    Ok((Admission::small(ctx).may_grow(), waited))
}

/// Undoes what an agent did (`undoAgent`). Users only; the owner of the agent or a tenant admin.
pub async fn undo(
    s: &Services,
    ctx: &Context,
    id: AgentId,
    req: UndoRequest,
) -> Result<UndoReport> {
    require_user_actor(ctx)?;
    // The owner or a tenant admin; others get `not_found` from `get`.
    let agent = s.agents.get(ctx, id).await?;
    if let Some(seqs) = &req.seqs {
        if seqs.is_empty() || seqs.len() > MAX_UNDO_ENTRIES {
            return Err(crate::identity::invalid(
                "seqs must hold 1 to 1000 sequence numbers",
            ));
        }
    } else if req.since.is_none() {
        return Err(crate::identity::invalid(
            "give since (and optionally until), or seqs",
        ));
    }
    if let (Some(a), Some(b)) = (req.since, req.until)
        && a > b
    {
        return Err(crate::identity::invalid("since must be before until"));
    }

    // Only the part of the journal from the first entry that can be undone: the selected
    // entries, and the later entries of other actors (for `changed_later`).
    let after = match (&req.seqs, req.since) {
        (Some(seqs), _) => seqs
            .iter()
            .min()
            .map(|m| m.saturating_sub(1))
            .filter(|m| *m > 0),
        (None, Some(since)) => after_for_time(s.journal.as_ref(), ctx, since).await?,
        (None, None) => None,
    };
    let mut all = read_all(s.journal.as_ref(), ctx, after).await?;
    let held = if req.dry_run {
        Admission::small(ctx)
    } else {
        let others = Others::new(&all, agent.id);
        let open = picked(&all, agent.id, &req)
            .into_iter()
            .filter(|e| others.first_after(e).is_none());
        let (held, waited) = place_for(s, ctx, open).await?;
        if waited {
            // Others can have changed the same items meanwhile.
            all = read_all(s.journal.as_ref(), ctx, after).await?;
        }
        held
    };
    let entries = picked(&all, agent.id, &req);
    // After the wait too: an item that the caller cannot see now is `permission_denied`, and the
    // report does not say who changed it later.
    let visible_nodes = visible_of(s, ctx, &entries).await?;
    let others = Others::new(&all, agent.id);
    let mut report = UndoReport {
        dry_run: req.dry_run,
        reverted: Vec::new(),
        skipped: Vec::new(),
        change: None,
    };
    for e in entries {
        let can_view = e.node_id.is_none_or(|n| visible_nodes.contains(&n));
        let blocked_by = if can_view {
            others.first_after(e)
        } else {
            None
        };
        let item = |reason: Option<UndoSkipReason>| UndoItem {
            seq: e.seq,
            node_id: e.node_id,
            event: e.event,
            reason,
            changed_by: if reason == Some(UndoSkipReason::ChangedLater) {
                blocked_by
            } else {
                None
            },
        };
        if undo_action(e.event).is_none() {
            report
                .skipped
                .push(item(Some(UndoSkipReason::Irreversible)));
            continue;
        }
        if !can_view {
            report
                .skipped
                .push(item(Some(UndoSkipReason::PermissionDenied)));
            continue;
        }
        if blocked_by.is_some() {
            report
                .skipped
                .push(item(Some(UndoSkipReason::ChangedLater)));
            continue;
        }
        if req.dry_run {
            report.reverted.push(item(None));
            continue;
        }
        match invert_held(s, ctx, e, Some(&held)).await {
            Ok(Some(change)) => {
                report.change = Some(change);
                report.reverted.push(item(None));
            }
            Ok(None) => report
                .skipped
                .push(item(Some(UndoSkipReason::Irreversible))),
            Err(Error::Api(api)) => {
                let reason = match api.code {
                    ErrorCode::PermissionDenied
                    | ErrorCode::NotFound
                    | ErrorCode::ScopeExceeded
                    | ErrorCode::UserRequired => UndoSkipReason::PermissionDenied,
                    _ => UndoSkipReason::ChangedLater,
                };
                report.skipped.push(item(Some(reason)));
            }
            Err(other) => return Err(other),
        }
    }
    if !req.dry_run {
        s.audit
            .record(
                ctx,
                crate::identity::audit_entry(
                    "agent.undo",
                    "agent",
                    agent.id,
                    serde_json::json!({
                        "reverted": report.reverted.len(),
                        "skipped": report.skipped.len(),
                    }),
                ),
            )
            .await?;
    }
    Ok(report)
}

fn field<'a>(data: &'a Value, key: &str) -> Result<&'a Value> {
    data.get(key)
        .filter(|v| !v.is_null())
        .ok_or_else(|| Error::Internal(format!("journal entry without `{key}`")))
}

fn uuid_field(data: &Value, key: &str) -> Result<Uuid> {
    field(data, key)?
        .as_str()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| Error::Internal(format!("journal entry: `{key}` is not a UUID")))
}

fn str_field(data: &Value, key: &str) -> Result<String> {
    field(data, key)?
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| Error::Internal(format!("journal entry: `{key}` is not a string")))
}

fn json_field<T: serde::de::DeserializeOwned>(data: &Value, key: &str) -> Result<T> {
    serde_json::from_value(field(data, key)?.clone())
        .map_err(|e| Error::Internal(format!("journal entry: `{key}`: {e}")))
}

/// The optional UUID `key` (`None` when absent or `null`).
fn opt_uuid(data: &Value, key: &str) -> Option<Uuid> {
    data.get(key)
        .and_then(Value::as_str)
        .and_then(|s| s.parse().ok())
}

/// The grantee of a removed grant. The entry names an email grant by its ID (card ERASE-1); `None`
/// when its address is no longer kept.
async fn grantee_of(s: &Services, ctx: &Context, data: &Value) -> Result<Option<Grantee>> {
    let mut data = data.clone();
    crate::journal::fill_addresses(&*s.journal, ctx, std::iter::once(&mut data)).await?;
    let grantee = field(&data, "grantee")?;
    if grantee["type"].as_str() == Some("email") && grantee["email"].as_str().is_none() {
        return Ok(None);
    }
    json_field(&data, "grantee").map(Some)
}

/// Applies the inverse of one entry as the caller in `ctx`. `Ok(None)` when the entry has no
/// inverse after all (for example the first version of a file).
pub async fn invert(s: &Services, ctx: &Context, e: &JournalEntry) -> Result<Option<ChangeInfo>> {
    invert_held(s, ctx, e, None).await
}

/// [`invert`] as a step of an undo that holds a place for its moves.
async fn invert_held(
    s: &Services,
    ctx: &Context,
    e: &JournalEntry,
    held: Option<&Admission>,
) -> Result<Option<ChangeInfo>> {
    use EventType::*;
    let node = || {
        e.node_id
            .ok_or_else(|| Error::Internal("journal entry without node".into()))
    };
    let d = &e.data;
    let change = match e.event {
        NodeCreated | NodeCopied | NodeRestored => s.nodes.trash(ctx, node()?, None).await?.change,
        NodeRenamed => {
            s.nodes
                .rename(
                    ctx,
                    node()?,
                    str_field(d, "old_name")?,
                    OnConflict::Fail,
                    None,
                )
                .await?
                .change
        }
        NodeMoved => {
            s.nodes
                .move_admitted(
                    ctx,
                    node()?,
                    MoveRequest {
                        parent_id: NodeId(uuid_field(d, "old_parent_id")?),
                        name: Some(str_field(d, "old_name")?),
                        on_conflict: OnConflict::Fail,
                        if_revision: None,
                    },
                    held,
                )
                .await?
                .change
        }
        NodeTrashed => {
            s.nodes
                .restore(ctx, node()?, RestoreRequest::default())
                .await?
                .change
        }
        // A confirmation of classes is by a person only (card K-1), never an agent's change.
        NodePurged
        | ShareLinkRevoked
        | DatabaseColumnsConfirmed
        | AppTelemetryFieldsConfirmed
        | AppApprovalDecided
        | AppEventsRedelivered
        | AppEventsReplayed
        | AppEventsDiscarded => {
            return Ok(None);
        }
        VersionCreated | VersionRestored => match opt_uuid(d, "previous_version_id") {
            Some(prev) => {
                s.versions
                    .restore(ctx, node()?, VersionId(prev))
                    .await?
                    .change
            }
            None => return Ok(None),
        },
        VersionLabeled => {
            let old: Option<String> = d
                .get("old_label")
                .and_then(Value::as_str)
                .map(str::to_string);
            s.versions
                .set_label(ctx, node()?, VersionId(uuid_field(d, "version_id")?), old)
                .await?
                .change
        }
        TagAttached => {
            s.tags
                .detach(ctx, node()?, TagId(uuid_field(d, "tag_id")?))
                .await?
                .change
        }
        TagDetached => {
            s.tags
                .attach(ctx, node()?, TagId(uuid_field(d, "tag_id")?))
                .await?
                .change
        }
        GrantAdded => {
            s.sharing
                .remove_grant(ctx, node()?, GrantId(uuid_field(d, "grant_id")?))
                .await?
                .change
        }
        GrantUpdated => {
            let old: Role = json_field(d, "old_role")?;
            s.sharing
                .update_grant(ctx, node()?, GrantId(uuid_field(d, "grant_id")?), old)
                .await?
                .change
        }
        GrantRemoved => {
            // The address is no longer kept: nobody to give the grant back to.
            let Some(grantee) = grantee_of(s, ctx, d).await? else {
                return Ok(None);
            };
            let role: Role = json_field(d, "role")?;
            s.sharing
                .add_grant(ctx, node()?, grantee, role)
                .await?
                .change
        }
        ShareLinkCreated => {
            s.sharing
                .revoke_share_link(ctx, ShareLinkId(uuid_field(d, "share_link_id")?))
                .await?
                .change
        }
        // The sharing area has no store method for `updateNodeSharing` in the `SharingStore`
        // trait yet. When it adds one (for example `update_node_sharing(ctx, node, Option<bool>)`),
        // this arm calls it with `old_editors_can_share`. Until then the entry is skipped.
        NodeSharingUpdated => return Ok(None),
        DatabaseGrantCreated => {
            s.databases
                .revoke_grant(ctx, node()?, uuid_field(d, "grant_id")?)
                .await?
                .change
        }
        AppRoleGranted => {
            s.apps
                .remove_app_role_grant(ctx, node()?, uuid_field(d, "role_grant_id")?)
                .await?
                .change
        }
        AppRoleRevoked => {
            let Some(grantee) = grantee_of(s, ctx, d).await? else {
                return Ok(None);
            };
            let req = crate::apps::roles::AddRoleGrant {
                role: str_field(d, "role")?,
                grantee,
                notify: false,
            };
            s.apps.add_app_role_grant(ctx, node()?, req).await?.change
        }
        // `undo_action` gives `None`: skipped as irreversible before this point.
        DatabaseGrantRevoked | AppSettingsChanged => return Ok(None),
        // `undo_action` gives `None` (card W-2s).
        AppDeployed | AppDeploymentFailed | AppRolledBack | AppRollbackSuggested => {
            return Ok(None);
        }
        // `undo_action` gives `None` (card B-1).
        AppBindingGranted | AppBindingRevoked => return Ok(None),
        // `undo_action` gives `None`: a rotation is not undone (card W-4).
        AppSecretChanged => return Ok(None),
        // `undo_action` gives `None`: partner API key creation is users only, revocation is final
        // (card B-3a).
        AppApiKeyCreated | AppApiKeyRevoked => return Ok(None),
        // `undo_action` gives `None`: custom domains need DNS proof (card W-5).
        AppDomainAdded | AppDomainRemoved => return Ok(None),
        // `undo_action` gives `None` (card X-1).
        IssueCreated | IssueStatusChanged => return Ok(None),
        // `undo_action` gives `None`: a reveal request is a user's, a decision the reporter's
        // consent (card X-2); an agent never undoes either.
        IssueRevealRequested | IssueRevealDecided => return Ok(None),
        // `undo_action` gives `None`: only a person decides an approval.
        DatabaseApprovalDecided => return Ok(None),
        // `undo_action` gives `None`: the branch's `node.created` entry trashes the branch.
        DatabaseBranchCreated
        | DatabaseRestoreStarted
        | DatabaseRestored
        | DatabaseRestoreFailed => return Ok(None),
        // `undo_action` gives `None` (card D-2).
        DatabaseMigrationApplied | DatabaseMigrationFailed => return Ok(None),
        // `undo_action` gives `None`: the setup's nodes have their own entries (card L-2).
        TemplateInstantiated => return Ok(None),
        // `undo_action` gives `None`: only a person publishes a project (card V-1a).
        ProjectPublicationChanged => return Ok(None),
        // `undo_action` gives `None`: a type of a newer release (backlog P-57).
        Unknown(_) => return Ok(None),
    };
    Ok(Some(change))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actor::Actor;
    use crate::ids::{TenantId, UserId};
    use crate::paging::{Cursor, Page};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A journal of `n` entries one minute apart, with seq gaps; counts the entries it returns.
    struct FakeJournal {
        entries: Vec<JournalEntry>,
        returned: AtomicUsize,
    }

    impl FakeJournal {
        fn new(n: i64, start: OffsetDateTime) -> Self {
            let t = TenantId::new();
            let actor = Actor::user(UserId::new());
            let entries = (1..=n)
                .map(|i| JournalEntry {
                    tenant_id: t,
                    seq: i * 2,
                    node_id: None,
                    revision: None,
                    event: EventType::NodeCreated,
                    actor,
                    at: start + time::Duration::minutes(i),
                    data: serde_json::json!({}),
                })
                .collect();
            Self {
                entries,
                returned: AtomicUsize::new(0),
            }
        }
    }

    #[async_trait::async_trait]
    impl Journal for FakeJournal {
        async fn read(
            &self,
            _ctx: &Context,
            after: Option<i64>,
            limit: u32,
        ) -> Result<Page<JournalEntry>> {
            let items: Vec<JournalEntry> = self
                .entries
                .iter()
                .filter(|e| after.is_none_or(|a| e.seq > a))
                .take(limit as usize)
                .cloned()
                .collect();
            self.returned.fetch_add(items.len(), Ordering::Relaxed);
            let more = items
                .last()
                .is_some_and(|l| self.entries.last().is_some_and(|last| last.seq > l.seq));
            Ok(Page {
                next_cursor: more
                    .then(|| items.last().map(|l| Cursor(l.seq.to_string())))
                    .flatten(),
                items,
            })
        }

        async fn latest_seq(&self, _ctx: &Context) -> Result<i64> {
            Ok(self.entries.last().map_or(0, |e| e.seq))
        }

        async fn node_entries(
            &self,
            _ctx: &Context,
            _node: crate::ids::NodeId,
            _before: i64,
            _events: &[EventType],
            _limit: u32,
        ) -> Result<Vec<JournalEntry>> {
            Ok(Vec::new())
        }

        async fn grant_addresses(
            &self,
            _ctx: &Context,
            _grants: &[Uuid],
        ) -> Result<HashMap<Uuid, String>> {
            Ok(HashMap::new())
        }
    }

    fn ctx() -> Context {
        Context {
            tenant: TenantId::new(),
            actor: Actor::user(UserId::new()),
            scope: None,
            idempotency_key: None,
        }
    }

    /// Card ERASE-1: after the retention deleted the oldest entries, the search for a time still
    /// ends, before, at and after the oldest kept entry.
    #[tokio::test]
    async fn a_time_window_works_after_the_retention() {
        let j = crate::journal::memory::MemoryJournal::default();
        let c = ctx();
        let entry = || crate::journal::NewEntry {
            node_id: None,
            revision: None,
            event: EventType::NodeCreated,
            data: serde_json::json!({}),
        };
        for _ in 0..40 {
            j.append(&c, entry()).unwrap();
        }
        for oldest in [2, 21, 33, 40, 41] {
            j.prune_before(c.tenant, oldest);
            for since in [crate::now() - time::Duration::days(1), crate::now()] {
                let agent = AgentId(c.actor.actor.id.0);
                let got = entries_of(&j, &c, agent, Some(since - time::Duration::hours(1)), None)
                    .await
                    .unwrap();
                assert_eq!(got.len() as i64, 41 - oldest, "oldest {oldest}");
            }
            // Later than every entry, also with the clock margin.
            let late = crate::now() + time::Duration::days(1);
            let after = after_for_time(&j, &c, late).await.unwrap();
            assert_eq!(after, Some(40), "oldest {oldest}");
        }
    }

    #[tokio::test]
    async fn a_time_window_reads_only_from_its_start() {
        let start = crate::now() - time::Duration::days(30);
        let j = FakeJournal::new(10_000, start);
        let c = ctx();
        // `since` is minute 9000: the read starts within the clock margin before it.
        let since = start + time::Duration::minutes(9000);
        let after = after_for_time(&j, &c, since).await.unwrap().unwrap();
        let first = j.entries.iter().find(|e| e.seq > after).unwrap();
        assert!(first.at < since);
        assert!(first.at >= since - time::Duration::seconds(CLOCK_MARGIN_SECONDS));
        j.returned.store(0, Ordering::Relaxed);
        let entries = read_all(&j, &c, Some(after)).await.unwrap();
        assert!(entries.iter().any(|e| e.at == since));
        assert!(j.returned.load(Ordering::Relaxed) < 1100);
        // Before the first entry: from the start. After the last: nothing to read.
        assert_eq!(after_for_time(&j, &c, start).await.unwrap(), None);
        let late = after_for_time(&j, &c, start + time::Duration::days(60))
            .await
            .unwrap();
        assert_eq!(late, Some(20_000));
    }

    // ------------------------------------------------------------ inverses of area 1

    use crate::nodes::{CopyRequest, NewNode, NodeKind, OnConflict as Oc};

    /// A user with a personal tenant in fresh in-memory services, and the user's context.
    async fn personal() -> (Services, Context, NodeId) {
        let s = Services::in_memory();
        let login = crate::identity::VerifiedLogin {
            issuer: "https://idp.ruum.test".into(),
            subject: format!("undo-{}", Uuid::now_v7()),
            email: Some(format!("undo-{}@example.test", Uuid::now_v7())),
            email_verified: true,
            name: Some("Undo".into()),
            id_token: None,
        };
        let user = s.identity.upsert_from_login(&login).await.unwrap();
        let (tenant, _) = s.tenants.list_for_user(user.id).await.unwrap().remove(0);
        let ctx = Context {
            tenant: tenant.id,
            actor: Actor::user(user.id),
            scope: None,
            idempotency_key: None,
        };
        (s, ctx, tenant.root_node_id)
    }

    fn new_node(parent: NodeId, name: &str, kind: NodeKind) -> NewNode {
        NewNode {
            parent_id: parent,
            name: name.into(),
            kind,
            node_type: None,
            link: None,
            on_conflict: Oc::Fail,
        }
    }

    /// The newest journal entry of the tenant.
    async fn last(s: &Services, ctx: &Context) -> JournalEntry {
        let latest = s.journal.latest_seq(ctx).await.unwrap();
        s.journal
            .read(ctx, Some(latest - 1), 1)
            .await
            .unwrap()
            .items
            .remove(0)
    }

    /// Inverts the newest entry, which must be of type `event`.
    async fn undo_last(s: &Services, ctx: &Context, event: EventType) -> Option<ChangeInfo> {
        let e = last(s, ctx).await;
        assert_eq!(e.event, event);
        invert(s, ctx, &e).await.unwrap()
    }

    /// Backlog P-57: an agent's entry of a type that a newer release wrote (rolling deploy) is
    /// skipped as irreversible; the undo does not fail and still reverts the other entries.
    #[tokio::test]
    async fn an_entry_of_a_newer_release_is_skipped_as_irreversible() {
        let (s, h) = Services::in_memory_with_handles();
        let login = crate::identity::VerifiedLogin {
            issuer: "https://idp.ruum.test".into(),
            subject: format!("undo-{}", Uuid::now_v7()),
            email: Some(format!("undo-{}@example.test", Uuid::now_v7())),
            email_verified: true,
            name: Some("Undo".into()),
            id_token: None,
        };
        let user = s.identity.upsert_from_login(&login).await.unwrap();
        let (tenant, _) = s.tenants.list_for_user(user.id).await.unwrap().remove(0);
        let ctx = Context {
            tenant: tenant.id,
            actor: Actor::user(user.id),
            scope: None,
            idempotency_key: None,
        };
        let agent = s
            .agents
            .register(
                &ctx,
                super::super::NewAgent {
                    name: "bot".into(),
                    description: None,
                    scope: super::super::AgentScope {
                        subtree: None,
                        max_role: Role::Edit,
                        expires_at: None,
                        budget: Default::default(),
                    },
                },
            )
            .await
            .unwrap();
        let ac = Context {
            tenant: tenant.id,
            actor: Actor {
                actor: crate::actor::PrincipalRef {
                    kind: crate::actor::PrincipalKind::Agent,
                    id: agent.id.into(),
                },
                on_behalf_of: Some(user.id),
            },
            scope: Some(agent.scope.as_scope()),
            idempotency_key: None,
        };
        let a = s
            .nodes
            .create(&ac, new_node(tenant.root_node_id, "A", NodeKind::Folder))
            .await
            .unwrap()
            .value;
        let created = s.journal.latest_seq(&ctx).await.unwrap();
        let newer = h.journal.append_as_newer_release(
            &ac,
            Some(a.id),
            "app.from_a_newer_release",
            serde_json::json!({}),
        );
        let report = undo(
            &s,
            &ctx,
            agent.id,
            UndoRequest {
                since: None,
                until: None,
                seqs: Some(vec![created, newer]),
                dry_run: false,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            report.reverted.iter().map(|i| i.seq).collect::<Vec<_>>(),
            vec![created]
        );
        assert_eq!(report.skipped.len(), 1);
        let skipped = &report.skipped[0];
        assert_eq!(skipped.seq, newer);
        assert_eq!(skipped.reason, Some(UndoSkipReason::Irreversible));
        assert_eq!(
            serde_json::to_value(skipped).unwrap()["type"],
            "app.from_a_newer_release"
        );
        assert!(s.nodes.get(&ctx, a.id).await.unwrap().trashed_at.is_some());
    }

    /// Card ERASE-1: the entry of a removed email grant names the grant only; the undo finds the
    /// address next to the journal, and skips the entry when the address is no longer kept.
    #[tokio::test]
    async fn a_removed_email_grant_comes_back_by_its_kept_address() {
        let (s, ctx, root) = personal().await;
        let grantee = Grantee::Email {
            email: "guest@example.test".into(),
        };
        let g = s
            .sharing
            .add_grant(&ctx, root, grantee.clone(), Role::View)
            .await
            .unwrap()
            .value;
        s.sharing.remove_grant(&ctx, root, g.id).await.unwrap();
        let mut e = last(&s, &ctx).await;
        assert_eq!(e.data["grantee"], serde_json::json!({ "type": "email" }));
        assert!(undo_last(&s, &ctx, EventType::GrantRemoved).await.is_some());
        let back = s
            .sharing
            .list_grants(&ctx, root, Default::default())
            .await
            .unwrap();
        assert!(back.items.iter().any(|x| x.grantee == grantee));
        e.data["grant_id"] = serde_json::json!(Uuid::now_v7());
        assert!(invert(&s, &ctx, &e).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn node_events_are_inverted() {
        let (s, ctx, root) = personal().await;
        let n = &s.nodes;

        // node.created -> trash.
        let a = n
            .create(&ctx, new_node(root, "A", NodeKind::Folder))
            .await
            .unwrap()
            .value;
        assert!(undo_last(&s, &ctx, EventType::NodeCreated).await.is_some());
        assert!(n.get(&ctx, a.id).await.unwrap().trashed_at.is_some());

        // node.trashed -> restore.
        assert!(undo_last(&s, &ctx, EventType::NodeTrashed).await.is_some());
        assert!(n.get(&ctx, a.id).await.unwrap().trashed_at.is_none());

        // node.restored -> trash; then restore it again for the next steps.
        assert!(undo_last(&s, &ctx, EventType::NodeRestored).await.is_some());
        n.restore(&ctx, a.id, Default::default()).await.unwrap();

        // node.renamed -> the old name.
        let f = n
            .create(&ctx, new_node(a.id, "f.txt", NodeKind::File))
            .await
            .unwrap()
            .value;
        n.rename(&ctx, f.id, "g.txt".into(), Oc::Fail, None)
            .await
            .unwrap();
        assert!(undo_last(&s, &ctx, EventType::NodeRenamed).await.is_some());
        assert_eq!(n.get(&ctx, f.id).await.unwrap().name, "f.txt");

        // node.moved -> the old parent and name.
        let b = n
            .create(&ctx, new_node(root, "B", NodeKind::Folder))
            .await
            .unwrap()
            .value;
        n.move_node(
            &ctx,
            f.id,
            MoveRequest {
                parent_id: b.id,
                name: Some("h.txt".into()),
                on_conflict: Oc::Fail,
                if_revision: None,
            },
        )
        .await
        .unwrap();
        assert!(undo_last(&s, &ctx, EventType::NodeMoved).await.is_some());
        let back = n.get(&ctx, f.id).await.unwrap();
        assert_eq!((back.parent_id, back.name.as_str()), (Some(a.id), "f.txt"));

        // node.copied -> the copy goes to the trash (with its subtree).
        let copy = n
            .copy(
                &ctx,
                a.id,
                CopyRequest {
                    parent_id: b.id,
                    name: None,
                    on_conflict: Oc::Fail,
                },
            )
            .await
            .unwrap()
            .value;
        assert!(undo_last(&s, &ctx, EventType::NodeCopied).await.is_some());
        assert!(n.get(&ctx, copy.id).await.unwrap().trashed_at.is_some());
        // The node.created entries of the copied children: trashing a node that is already in
        // the trash is a no-op, so undoing them all (newest first) needs no special case.
        let child = s
            .journal
            .read(&ctx, None, 1000)
            .await
            .unwrap()
            .items
            .into_iter()
            .rev()
            .find(|e| {
                e.event == EventType::NodeCreated
                    && e.data.get("copied_from").is_some_and(|v| !v.is_null())
            })
            .unwrap();
        let c = invert(&s, &ctx, &child).await.unwrap().unwrap();
        assert!(c.seq.is_none());

        // node.purged has no inverse.
        n.purge(&ctx, copy.id).await.unwrap();
        assert!(undo_last(&s, &ctx, EventType::NodePurged).await.is_none());
    }

    #[tokio::test]
    async fn tag_events_are_inverted() {
        let (s, ctx, root) = personal().await;
        let f = s
            .nodes
            .create(&ctx, new_node(root, "f.txt", NodeKind::File))
            .await
            .unwrap()
            .value;
        let tag = s
            .tags
            .create(&ctx, "Garden".into(), None)
            .await
            .unwrap()
            .value;

        // tag.attached -> detach.
        s.tags.attach(&ctx, f.id, tag.id).await.unwrap();
        assert!(undo_last(&s, &ctx, EventType::TagAttached).await.is_some());
        assert!(s.tags.tags_of(&ctx, f.id).await.unwrap().is_empty());

        // tag.detached -> attach.
        assert!(undo_last(&s, &ctx, EventType::TagDetached).await.is_some());
        let ids: Vec<TagId> = s
            .tags
            .tags_of(&ctx, f.id)
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(ids, vec![tag.id]);
    }

    #[tokio::test]
    async fn an_inverse_on_a_changed_node_is_refused() {
        let (s, ctx, root) = personal().await;
        let n = &s.nodes;
        let f = n
            .create(&ctx, new_node(root, "f.txt", NodeKind::File))
            .await
            .unwrap()
            .value;
        n.rename(&ctx, f.id, "g.txt".into(), Oc::Fail, None)
            .await
            .unwrap();
        let renamed = last(&s, &ctx).await;
        // The old name is taken meanwhile: the inverse fails with a conflict
        // (`changed_later` in the undo report).
        n.create(&ctx, new_node(root, "F.TXT", NodeKind::File))
            .await
            .unwrap();
        let err = invert(&s, &ctx, &renamed).await.unwrap_err();
        assert_eq!(err.to_api().code, ErrorCode::NameTaken);
    }

    /// C-11 (decision 0003-6): an entry that another actor's later change blocks is skipped
    /// with `changed_later` and names the first such change in `changed_by`; reverted and
    /// other skipped entries carry no `changed_by`.
    #[tokio::test]
    async fn changed_later_names_the_first_later_change() {
        use super::super::{AgentScope, NewAgent};
        let (s, ctx, root) = personal().await;
        let user = ctx.actor.effective_user().unwrap();
        let agent = s
            .agents
            .register(
                &ctx,
                NewAgent {
                    name: "Helper".into(),
                    description: None,
                    scope: AgentScope {
                        subtree: None,
                        max_role: Role::Manage,
                        expires_at: None,
                        budget: Default::default(),
                    },
                },
            )
            .await
            .unwrap();
        let actx = Context {
            tenant: ctx.tenant,
            actor: Actor {
                actor: crate::actor::PrincipalRef {
                    kind: crate::actor::PrincipalKind::Agent,
                    id: agent.id.into(),
                },
                on_behalf_of: Some(user),
            },
            scope: Some(agent.scope.as_scope()),
            idempotency_key: None,
        };
        let since = crate::now() - time::Duration::seconds(1);
        let n = &s.nodes;
        let a = n
            .create(&actx, new_node(root, "a.txt", NodeKind::File))
            .await
            .unwrap()
            .value;
        let b = n
            .create(&actx, new_node(root, "b.txt", NodeKind::File))
            .await
            .unwrap()
            .value;
        // The user renames `a.txt` twice: the first rename is the one that blocks the undo.
        n.rename(&ctx, a.id, "a2.txt".into(), Oc::Fail, None)
            .await
            .unwrap();
        let first = last(&s, &ctx).await;
        n.rename(&ctx, a.id, "a3.txt".into(), Oc::Fail, None)
            .await
            .unwrap();
        let report = undo(
            &s,
            &ctx,
            agent.id,
            UndoRequest {
                since: Some(since),
                until: None,
                seqs: None,
                dry_run: true,
            },
        )
        .await
        .unwrap();
        assert_eq!(report.skipped.len(), 1, "{report:?}");
        let skipped = &report.skipped[0];
        assert_eq!(skipped.node_id, Some(a.id));
        assert_eq!(skipped.reason, Some(UndoSkipReason::ChangedLater));
        assert_eq!(skipped.changed_by, Some(first.actor));
        assert_eq!(skipped.changed_by, Some(Actor::user(user)));
        assert_eq!(report.reverted.len(), 1);
        assert_eq!(report.reverted[0].node_id, Some(b.id));
        assert_eq!(report.reverted[0].changed_by, None);
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["skipped"][0]["changed_by"]["actor"]["kind"], "user");
        assert!(json["reverted"][0].get("changed_by").is_none());
    }

    /// Decision 0003-1: each inverse runs the store's check for the caller, so a member whose
    /// content role was lowered to `view` cannot undo into a write (the undo report says
    /// `permission_denied`). The same member with `manage` can.
    #[tokio::test]
    async fn a_view_member_cannot_undo_into_a_write() {
        use crate::tenants::MemberRole;
        let (s, owner, _) = personal().await;
        let owner_user = owner.actor.effective_user().unwrap();
        let team = s
            .tenants
            .create_team(&Actor::user(owner_user), "Team".into())
            .await
            .unwrap();
        let oc = Context {
            tenant: team.id,
            ..owner.clone()
        };
        let login = crate::identity::VerifiedLogin {
            issuer: "https://idp.ruum.test".into(),
            subject: format!("undo-m-{}", Uuid::now_v7()),
            email: Some(format!("undo-m-{}@example.test", Uuid::now_v7())),
            email_verified: true,
            name: Some("Member".into()),
            id_token: None,
        };
        let member = s.identity.upsert_from_login(&login).await.unwrap();
        let (_, token) = s
            .tenants
            .invite(&oc, member.email.clone(), MemberRole::Member, None)
            .await
            .unwrap();
        s.tenants
            .accept_invitation(&Actor::user(member.id), &token)
            .await
            .unwrap();
        let mc = Context {
            tenant: team.id,
            actor: Actor::user(member.id),
            scope: None,
            idempotency_key: None,
        };
        // The member (content role `manage`) makes a folder.
        s.nodes
            .create(&mc, new_node(team.root_node_id, "f", NodeKind::Folder))
            .await
            .unwrap();
        let created = last(&s, &mc).await;
        assert_eq!(created.event, EventType::NodeCreated);
        // An admin lowers the member to `view`: the inverse (a trash) is refused.
        s.tenants
            .update_member(
                &oc,
                member.id,
                MemberRole::Member,
                Some(crate::authz::Role::View),
            )
            .await
            .unwrap();
        let err = invert(&s, &mc, &created).await.unwrap_err();
        assert!(
            matches!(
                err.to_api().code,
                ErrorCode::PermissionDenied | ErrorCode::NotFound
            ),
            "{err:?}"
        );
        // Back to `manage`: the inverse works.
        s.tenants
            .update_member(
                &oc,
                member.id,
                MemberRole::Member,
                Some(crate::authz::Role::Manage),
            )
            .await
            .unwrap();
        assert!(invert(&s, &mc, &created).await.unwrap().is_some());
    }

    /// Undo checks current view access on each entry's node before reporting `changed_later`,
    /// so entries on nodes the caller can no longer view are skipped as `permission_denied`
    /// with no `changed_by` actor.
    #[tokio::test]
    async fn undo_skips_unreadable_nodes_as_permission_denied() {
        use super::super::{AgentScope, NewAgent};
        use crate::tenants::MemberRole;

        let (s, owner, _) = personal().await;
        let owner_user = owner.actor.effective_user().unwrap();
        let team = s
            .tenants
            .create_team(&Actor::user(owner_user), "Undo Visibility".into())
            .await
            .unwrap();
        let oc = Context {
            tenant: team.id,
            ..owner.clone()
        };
        let guest_login = crate::identity::VerifiedLogin {
            issuer: "https://idp.ruum.test".into(),
            subject: format!("undo-guest-{}", Uuid::now_v7()),
            email: Some(format!("undo-guest-{}@example.test", Uuid::now_v7())),
            email_verified: true,
            name: Some("Guest".into()),
            id_token: None,
        };
        let guest = s.identity.upsert_from_login(&guest_login).await.unwrap();
        let (_, token) = s
            .tenants
            .invite(&oc, guest.email.clone(), MemberRole::Guest, None)
            .await
            .unwrap();
        s.tenants
            .accept_invitation(&Actor::user(guest.id), &token)
            .await
            .unwrap();
        let gc = Context {
            tenant: team.id,
            actor: Actor::user(guest.id),
            scope: None,
            idempotency_key: None,
        };

        let shared = s
            .nodes
            .create(&oc, new_node(team.root_node_id, "Shared", NodeKind::Folder))
            .await
            .unwrap()
            .value;
        let grant = s
            .sharing
            .add_grant(&oc, shared.id, Grantee::User { id: guest.id }, Role::Edit)
            .await
            .unwrap()
            .value;
        let file = s
            .nodes
            .create(&oc, new_node(shared.id, "plan.txt", NodeKind::File))
            .await
            .unwrap()
            .value;

        let agent = s
            .agents
            .register(
                &gc,
                NewAgent {
                    name: "Guest Helper".into(),
                    description: None,
                    scope: AgentScope {
                        subtree: Some(shared.id),
                        max_role: Role::Edit,
                        expires_at: None,
                        budget: Default::default(),
                    },
                },
            )
            .await
            .unwrap();
        let ac = Context {
            tenant: team.id,
            actor: Actor {
                actor: crate::actor::PrincipalRef {
                    kind: crate::actor::PrincipalKind::Agent,
                    id: agent.id.into(),
                },
                on_behalf_of: Some(guest.id),
            },
            scope: Some(agent.scope.as_scope()),
            idempotency_key: None,
        };

        let since = crate::now() - time::Duration::seconds(1);
        s.nodes
            .rename(&ac, file.id, "plan-v2.txt".into(), Oc::Fail, None)
            .await
            .unwrap();

        // Revoke the guest's access and then modify the node as the owner.
        s.sharing
            .remove_grant(&oc, shared.id, grant.id)
            .await
            .unwrap();
        s.nodes
            .rename(&oc, file.id, "plan-v3.txt".into(), Oc::Fail, None)
            .await
            .unwrap();

        for dry_run in [true, false] {
            let report = undo(
                &s,
                &gc,
                agent.id,
                UndoRequest {
                    since: Some(since),
                    until: None,
                    seqs: None,
                    dry_run,
                },
            )
            .await
            .unwrap();
            assert!(report.reverted.is_empty(), "{report:?}");
            assert_eq!(report.skipped.len(), 1, "{report:?}");
            let skipped = &report.skipped[0];
            assert_eq!(skipped.node_id, Some(file.id));
            assert_eq!(skipped.reason, Some(UndoSkipReason::PermissionDenied));
            assert_eq!(skipped.changed_by, None);
        }
    }

    /// An undo with a large move: a user, an agent of the user, a folder of three member links
    /// that the agent moved from `root` to `to` and then renamed.
    struct LargeMove {
        s: Services,
        h: crate::services::MemoryHandles,
        ctx: Context,
        agent: Context,
        id: AgentId,
        root: NodeId,
        to: NodeId,
        many: NodeId,
        links: Vec<NodeId>,
        since: OffsetDateTime,
    }

    impl LargeMove {
        async fn new() -> Self {
            let (s, h) = Services::in_memory_with_handles();
            let login = crate::identity::VerifiedLogin {
                issuer: "https://idp.ruum.test".into(),
                subject: format!("undo-{}", Uuid::now_v7()),
                email: Some(format!("undo-{}@example.test", Uuid::now_v7())),
                email_verified: true,
                name: Some("Undo".into()),
                id_token: None,
            };
            let user = s.identity.upsert_from_login(&login).await.unwrap();
            let (tenant, _) = s.tenants.list_for_user(user.id).await.unwrap().remove(0);
            let ctx = Context {
                tenant: tenant.id,
                actor: Actor::user(user.id),
                scope: None,
                idempotency_key: None,
            };
            let agent = s
                .agents
                .register(
                    &ctx,
                    super::super::NewAgent {
                        name: "mover".into(),
                        description: None,
                        scope: super::super::AgentScope {
                            subtree: None,
                            max_role: Role::Manage,
                            expires_at: None,
                            budget: Default::default(),
                        },
                    },
                )
                .await
                .unwrap();
            let actx = Context {
                actor: Actor {
                    actor: crate::actor::PrincipalRef {
                        kind: crate::actor::PrincipalKind::Agent,
                        id: agent.id.into(),
                    },
                    on_behalf_of: Some(user.id),
                },
                scope: Some(agent.scope.as_scope()),
                ..ctx.clone()
            };
            let root = tenant.root_node_id;
            let mut made = Vec::new();
            for name in ["To", "Many", "Targets"] {
                let n = s.nodes.create(&ctx, new_node(root, name, NodeKind::Folder));
                made.push(n.await.unwrap().value.id);
            }
            let (to, many) = (made[0], made[1]);
            let mut links = Vec::new();
            for i in 0..3 {
                let file = new_node(made[2], &format!("t{i}"), NodeKind::File);
                let target = s.nodes.create(&ctx, file).await.unwrap().value.id;
                let link = NewNode {
                    link: Some(crate::nodes::LinkSpec {
                        target,
                        kind: crate::nodes::LinkKind::Member,
                    }),
                    ..new_node(many, &format!("l{i}"), NodeKind::Link)
                };
                links.push(s.nodes.create(&ctx, link).await.unwrap().value.id);
            }
            h.nodes.large_turns().set_from(2);
            let w = Self {
                since: crate::now(),
                id: agent.id,
                agent: actx,
                s,
                h,
                ctx,
                root,
                to,
                many,
                links,
            };
            w.agent_moves(many, to).await;
            w
        }

        async fn agent_moves(&self, id: NodeId, parent_id: NodeId) {
            let req = MoveRequest {
                parent_id,
                name: None,
                on_conflict: Oc::Fail,
                if_revision: None,
            };
            self.s.nodes.move_node(&self.agent, id, req).await.unwrap();
        }

        async fn undo(&self) -> Result<UndoReport> {
            let req = UndoRequest {
                since: Some(self.since),
                until: None,
                seqs: None,
                dry_run: false,
            };
            undo(&self.s, &self.ctx, self.id, req).await
        }

        async fn parent(&self, id: NodeId) -> Option<NodeId> {
            self.s.nodes.get(&self.ctx, id).await.unwrap().parent_id
        }
    }

    /// Without a place for its large move an undo is refused as a whole, before its first change;
    /// one that gets the place while it waits goes on.
    #[tokio::test(start_paused = true)]
    async fn an_undo_waits_for_the_place_of_a_large_move() {
        let w = LargeMove::new().await;
        w.s.nodes
            .rename(&w.agent, w.many, "Renamed".into(), Oc::Fail, None)
            .await
            .unwrap();
        let turns = w.h.nodes.large_turns();
        let running = turns.take(&w.agent, 3).unwrap();
        let before = w.s.journal.latest_seq(&w.ctx).await.unwrap();
        let Err(Error::Api(e)) = w.undo().await else {
            panic!("the undo is not refused");
        };
        assert_eq!(e.code, ErrorCode::RateLimited);
        assert!(e.retry_after.is_some_and(|secs| secs > 0));
        assert_eq!(w.s.journal.latest_seq(&w.ctx).await.unwrap(), before);
        assert_eq!(w.parent(w.many).await, Some(w.to));

        let ends = async {
            tokio::time::sleep(PLACE_WAIT / 2).await;
            drop(running);
        };
        let (report, ()) = tokio::join!(w.undo(), ends);
        let report = report.unwrap();
        assert_eq!((report.reverted.len(), report.skipped.len()), (2, 0));
        assert_eq!(w.parent(w.many).await, Some(w.root));
        assert_eq!(w.s.nodes.get(&w.ctx, w.many).await.unwrap().name, "Many");
        // The place is free again.
        assert!(turns.take(&w.ctx, 3).unwrap().is_some());
    }

    /// What others change while an undo waits is seen: their change stays.
    #[tokio::test(start_paused = true)]
    async fn a_change_during_the_wait_of_an_undo_stays() {
        let w = LargeMove::new().await;
        let running = w.h.nodes.large_turns().take(&w.ctx, 3).unwrap();
        let ends = async {
            tokio::time::sleep(PLACE_WAIT / 2).await;
            w.s.nodes
                .rename(&w.ctx, w.many, "Mine".into(), Oc::Fail, None)
                .await
                .unwrap();
            drop(running);
        };
        let (report, ()) = tokio::join!(w.undo(), ends);
        let report = report.unwrap();
        assert!(report.reverted.is_empty(), "{report:?}");
        assert_eq!(report.skipped[0].reason, Some(UndoSkipReason::ChangedLater));
        assert_eq!(report.skipped[0].changed_by, Some(w.ctx.actor));
        assert_eq!(w.parent(w.many).await, Some(w.to));
    }

    /// An undo of small moves needs no place, also when it brings back what makes the last one
    /// large.
    #[tokio::test(start_paused = true)]
    async fn an_undo_that_makes_its_own_move_large_goes_on() {
        let w = LargeMove::new().await;
        w.agent_moves(w.links[0], w.root).await;
        let _running = w.h.nodes.large_turns().take(&w.ctx, 3).unwrap();
        let report = w.undo().await.unwrap();
        assert_eq!((report.reverted.len(), report.skipped.len()), (2, 0));
        assert_eq!(w.parent(w.links[0]).await, Some(w.many));
        assert_eq!(w.parent(w.many).await, Some(w.root));
    }
}
