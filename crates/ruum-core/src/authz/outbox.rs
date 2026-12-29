//! The outbox of relationship writes (table `authz_outbox`, migration 0001).
//!
//! Postgres is the source of truth, SpiceDB holds the same facts as relationships. A write that
//! changes relationships must never leave the two apart, so it goes in this order:
//!
//! 1. In the Postgres transaction of the change, [`enqueue`] stores the relationship updates.
//! 2. After the commit, [`apply`] sends them to SpiceDB ([`super::Authz::write`]). Touch and
//!    delete are idempotent, so a retry is safe. It stores the returned ZedToken and sets
//!    `applied_at`. [`apply_after_commit`] does this on a new connection and leaves a failure to
//!    the worker.
//! 3. A background worker ([`run_worker`], [`apply_pending`]) applies rows that step 2 did not
//!    finish (crash, SpiceDB down), oldest first per tenant.
//!
//! [`apply`] applies the pending rows of the tenant in `id` order up to the given row, under a
//! row lock, so two requests of one tenant never apply their updates out of order.
//!
//! Read-after-write: the request that wrote reads at least as fresh as the ZedToken of step 2
//! (the engine raises the request's floor); every other request, on any server, starts with
//! the floor [`latest_token`] of its tenant ([`PgFreshness`], decision 0002-4).
//!
//! Failures and the revocation window: a write commits and returns success even when step 2
//! fails (it retries a few times first, [`AFTER_COMMIT_RETRIES`]). Until the worker applies the
//! row, the engine still has the old relationships: a removed grant or a revoked share link
//! stays effective, and share-link access tokens issued before keep working (they live at most
//! [`crate::sharing::rules::LINK_ACCESS_TOKEN_SECONDS`]). Each failure is recorded on the row
//! that failed (`attempts`, `last_error`); from [`STUCK_ATTEMPTS`] attempts on, every failure is
//! logged at error level. [`pending_stats`] gives the count and the age of the oldest pending
//! row; the worker logs an error while that age is above [`PENDING_ALERT_SECONDS`].
//!
//! # A row that the engine refuses (card TREE-1, AUTHZ-1)
//!
//! While the engine is away, the rows of a tenant wait in their order. A row that the engine
//! *refuses* ([`Error::EngineRefused`]: the same write fails for ever) must not hold back the
//! later rows of its tenant, above all not the revocations. So it is set aside:
//!
//! - Everything in it that the engine takes is applied, in the order of [`super::batch`]. The
//!   row stays pending with only the updates that are left, and `retry_at` (migration 0074) says
//!   when to try them again ([`backoff_seconds`]). The refusal is logged at error level.
//! - The later rows go on. **The newest row owns what it names** ([`settle`]): before anything of
//!   the tenant is sent, what a row tried before still wants moves to the newest pending row
//!   about the same thing ([`Key`]: the place or the share setting of a node, the role of a
//!   person in the tenant, or one relationship). So a late try never brings back what a later row took away, not even
//!   until that row goes, and never works on half a role or half a move.
//!   A change that commits after this pass read the rows is not seen: then the old update takes
//!   effect as if it had been applied just before that commit, and the revocation window of the
//!   new row starts, as for every change.
//! - A row that was tried before and gets something applied makes all waiting rows of the tenant
//!   due, the later ones in the same pass. So rows that waited take effect in their order: a move
//!   into a shared folder is never there for minutes without the later move out of it.
//! - One case stays closed, the *hold* ([`Hold`]): when the refused update takes rights away by a
//!   touch ([`super::batch::NARROWING`], for example `content_viewer`), a later touch could give
//!   more than anybody meant. Then the other rows apply only what cannot do that ([`send`]):
//!   touches that take rights away, deletes that take rights away, a step from one content role to
//!   another, and moves. A move goes as one request with its new place. The content roles work at
//!   the root of the tenant, and a move does not change the root. A refused `editors_share_off`
//!   matters for a move only when its node is above or below the moved one ([`is_related`]).
//!   Then the move also sets `editors_share_off` on the moved node until the hold ends, so the
//!   people who edit it get no `share` from the move. When the engine refuses that as well, only
//!   the old place goes, if no share setting goes with it. Everything else waits with a `retry_at`
//!   of its own.
//!
//! - A refused *move* is a hold too: the node is still at its old place, so a grant on that place,
//!   a share setting of the node, or a new item below the node would give more than the old and the
//!   new state. Purges keep their `parent` deletes. Other moves go, if they have nothing to do with
//!   the node or its old place ([`is_related`]); else they only leave their old place. So of two
//!   refused moves, one inside the other, neither shows the inner node on the way.
//! - A node that left its old place and has no new one, or a new node whose place was refused, holds
//!   grants, share settings and what comes below it, but no other move.
//! - A refused *delete* of something that gives rights holds grants, share settings and steps to a
//!   higher role. A move goes with the guard.
//! - A row that was tried before also waits for the moves and the limits of later rows that were
//!   never tried ([`later_hold`]): they are committed, so what it gives must not come first.
//!
//! The previous release does not know `retry_at`. It tries a row that is set aside again and
//! holds the later rows back, as it always did; it never applies them out of order.
//!
//! # Tenants do not wait for each other (RELIABILITY-4)
//!
//! [`apply_pending`] gives every tenant a turn with its own oldest due rows, three tenants at the
//! same time. In a turn it sends nothing more after [`PASS_TIME`]: the rest of a long row stays
//! due. It passes over a tenant whose rows another server or a request works on. Each statement
//! for a tenant has a time limit.
//!
//! Row-level security: [`enqueue`] runs in the caller's transaction, which has set
//! `ruum.tenant_id`. The functions that take a pool set `ruum.system = 'on'` (worker) or
//! `ruum.tenant_id` (one tenant) on their own transactions.

use super::batch::{NARROWING, Stage, Unit, WRITE_PART, last_of_each, units};
use super::{Authz, ConsistencyToken, ObjectRef, Relationship, RelationshipUpdate, SubjectRef};
use crate::error::{Error, Result};
use crate::ids::TenantId;
use sqlx::{PgConnection, PgPool, Row};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How many times [`apply_after_commit`] tries again (after 50 ms, then 200 ms) before it leaves
/// the rows to the worker.
pub const AFTER_COMMIT_RETRIES: usize = 2;

/// From this many failed attempts on one row, the failures are logged at error level (an alert):
/// the row holds back the later rows of its tenant.
pub const STUCK_ATTEMPTS: i32 = 10;

/// The most due rows of one tenant that one round of the worker applies.
const ROWS_PER_TENANT: i64 = 500;

/// The most single updates of one row that are tried and refused in one go. More refusals mean
/// that the engine refuses everything (no schema), so the rest waits for the next try.
/// Provisional: not measured.
const MAX_REFUSALS: usize = 20;

/// After this time a pass over the rows of one tenant sends nothing more, so the other tenants get
/// their turn; the rest stays due. One request is always sent. Provisional: not measured.
const PASS_TIME: Duration = Duration::from_secs(5);

/// How much longer a pass goes on while it met only rows that wait, so that it comes to the rows
/// that they wait for. Provisional: not measured.
const WAIT_TIME: Duration = Duration::from_secs(5);

/// The longest search for the later rows that own what a row tried before still wants
/// ([`owners`]). Provisional: not measured.
const OWNERS_TIME: Duration = Duration::from_secs(2);

/// The first and the longest wait before a refused row is tried again. Provisional: a refusal
/// ends only with a repair or a release, so a try every ten minutes is enough and costs little.
const FIRST_RETRY_SECONDS: i64 = 30;
const LONGEST_RETRY_SECONDS: i64 = 600;

/// The worker logs an error while the oldest pending row is older than this. Provisional.
pub const PENDING_ALERT_SECONDS: f64 = 300.0;

/// How often the worker reads [`pending_stats`].
const STATS_EVERY: Duration = Duration::from_secs(60);

/// Whether a row was tried in vain: refused, or behind a refused row. A row that failed only
/// because the engine was away is no such row: nothing of it was refused, and it keeps its turn.
/// `last_error` says so ([`AWAY`]). Every other failed row counts, also one of the previous
/// release, which writes its errors without a mark: in doubt a row was refused.
const TRIED: &str = "(retry_at is not null \
     or (attempts > 0 and coalesce(last_error, '') not like 'away: %'))";

/// How [`record_failure`] marks an error that is no refusal.
const AWAY: &str = "away: ";

/// How long a refused row waits after its try number `attempts` (from 1): twice as long each
/// time.
fn backoff_seconds(attempts: i32) -> i64 {
    let doublings = attempts.saturating_sub(1).clamp(0, 10) as u32;
    (FIRST_RETRY_SECONDS << doublings).min(LONGEST_RETRY_SECONDS)
}

/// Stores relationship updates in the caller's transaction. Returns the outbox row ID. The row has
/// the last update of each relationship only: a release from before card TREE-1 sends a row as it
/// is, and SpiceDB refuses a request that names one relationship twice, so after a rollback such a
/// row would hold back all later rows of its tenant.
pub async fn enqueue(
    conn: &mut PgConnection,
    tenant: TenantId,
    updates: &[RelationshipUpdate],
) -> Result<i64> {
    let updates = last_of_each(updates.to_vec());
    let json = serde_json::to_value(updates).map_err(|e| Error::Internal(e.to_string()))?;
    let id: i64 = sqlx::query_scalar(
        "insert into authz_outbox (tenant_id, updates) values ($1, $2) returning id",
    )
    .bind(tenant.0)
    .bind(json)
    .fetch_one(conn)
    .await?;
    Ok(id)
}

/// The relationships of `objects` that pending rows of the tenant still want to write. The engine
/// does not have them yet, so a purge that deletes what the engine has must name them too: the
/// newest row owns what it names, and nothing comes after the purge.
pub(crate) async fn pending_touches(
    conn: &mut PgConnection,
    tenant: TenantId,
    objects: &HashSet<ObjectRef>,
) -> Result<Vec<Relationship>> {
    let rows: Vec<serde_json::Value> = sqlx::query_scalar(
        "select updates from authz_outbox where tenant_id = $1 and applied_at is null order by id",
    )
    .bind(tenant.0)
    .fetch_all(conn)
    .await?;
    let mut out = Vec::new();
    for row in rows {
        let updates: Vec<RelationshipUpdate> = serde_json::from_value(row)
            .map_err(|e| Error::Internal(format!("authz outbox: bad updates: {e}")))?;
        out.extend(updates.into_iter().filter_map(|u| match u {
            RelationshipUpdate::Touch(r) if objects.contains(&r.object) => Some(r),
            _ => None,
        }));
    }
    Ok(out)
}

/// Applies one outbox row to the engine and marks it applied. Returns the ZedToken. Pending rows
/// of the same tenant with a smaller `id` are applied first. A row that is already applied
/// returns its stored token.
///
/// Call it inside a transaction (it locks the rows until the commit). On an engine error the
/// row stays pending and the error is returned; record it with [`record_failure`] on another
/// transaction, because the caller's transaction will roll back.
pub async fn apply(
    conn: &mut PgConnection,
    authz: &dyn Authz,
    tenant: TenantId,
    id: i64,
) -> Result<ConsistencyToken> {
    let done = apply_rows(conn, authz, tenant, id, PASS_TIME, Locked::Wait)
        .await
        .map_err(|f| f.error)?;
    done.token
        .ok_or_else(|| Error::EngineRefused(format!("authz outbox row {id} waits")))
}

/// A failed [`apply_rows`]: the row at which the engine failed (if it did) and the error.
struct ApplyFailure {
    row: Option<i64>,
    error: Error,
}

impl From<Error> for ApplyFailure {
    fn from(error: Error) -> Self {
        Self { row: None, error }
    }
}

impl From<sqlx::Error> for ApplyFailure {
    fn from(e: sqlx::Error) -> Self {
        Error::from(e).into()
    }
}

/// The end of [`apply_rows`].
struct Applied {
    /// The token of the asked row; `None` when that row waits (refused, or behind a refusal).
    token: Option<ConsistencyToken>,
    /// How many rows are applied now that were pending before.
    rows: usize,
    /// The rows that the engine refused in this call: row, attempts, updates left, message.
    refused: Vec<(i64, i32, usize, String)>,
}

/// What pending rows still want to take away by a touch, so what the other rows must not give
/// meanwhile (see the module docs).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Hold {
    /// A content role: until it is there, the member manages everything.
    roles: bool,
    /// The nodes that miss their `editors_share_off`: until it is there, the people who edit there
    /// can share.
    share: HashSet<ObjectRef>,
    /// The nodes that are still at an old place in the engine, and those old places. Until they
    /// move, what somebody gets there, or on the node, or on what comes below it, can be more
    /// than the old and the new state give.
    moved: HashSet<ObjectRef>,
    left: HashSet<ObjectRef>,
    /// The nodes that have no place in the engine yet: they left the old one, or they are new.
    /// What their new place takes away is not there yet.
    nowhere: HashSet<ObjectRef>,
    /// A delete of something that gives rights, for example `members_can_share`: with what it
    /// leaves in the engine a new right can give more than anybody meant.
    revoked: bool,
}

impl Hold {
    fn add(&mut self, updates: &[RelationshipUpdate]) {
        let new: HashSet<&ObjectRef> = updates
            .iter()
            .filter(|u| {
                matches!(
                    (Key::of(u), u),
                    (Key::Place(_), RelationshipUpdate::Touch(_))
                )
            })
            .map(|u| &u.relationship().object)
            .collect();
        let old: HashSet<&ObjectRef> = updates
            .iter()
            .filter(|u| {
                matches!(
                    (Key::of(u), u),
                    (Key::Place(_), RelationshipUpdate::Delete(_))
                )
            })
            .map(|u| &u.relationship().object)
            .collect();
        self.nowhere
            .extend(new.difference(&old).map(|node| (*node).clone()));
        for u in updates {
            // A delete and a touch: a move. A purged node is gone.
            if let (Key::Place(node), RelationshipUpdate::Delete(old)) = (Key::of(u), u)
                && new.contains(&node)
            {
                self.moved.insert(node);
                self.left.insert(old.subject.object.clone());
            }
            self.revoked |= Stage::of(u) == Stage::DeleteGranting;
            if Stage::of(u) == Stage::TouchNarrowing {
                if u.relationship().relation == SHARE_OFF {
                    self.share.insert(u.relationship().object.clone());
                } else {
                    self.roles = true;
                }
            }
        }
    }

    fn join(&mut self, other: &Self) {
        self.roles |= other.roles;
        self.share.extend(other.share.iter().cloned());
        self.moved.extend(other.moved.iter().cloned());
        self.left.extend(other.left.iter().cloned());
        self.nowhere.extend(other.nowhere.iter().cloned());
        self.revoked |= other.revoked;
    }

    /// The hold of the rows that were tried before and are not done.
    fn of<'a>(pending: impl IntoIterator<Item = &'a Pending>) -> Self {
        let mut hold = Self::default();
        for p in pending.into_iter().filter(|p| p.tried) {
            hold.add(&p.updates);
        }
        hold
    }

    fn any(&self) -> bool {
        self.roles
            || self.revoked
            || !self.share.is_empty()
            || !self.moved.is_empty()
            || !self.nowhere.is_empty()
    }
}

const SHARE_OFF: &str = "editors_share_off";

/// What an update is about. The newest row that names a key owns it. A row that touches something
/// of a place, a share setting or a role states it whole ([`before_newer`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Key {
    /// The place of a node.
    Place(ObjectRef),
    /// The share setting of a node. Not a part of the place: a row that changes one of them does
    /// not state the other, so it must not own it.
    Share(ObjectRef),
    /// The role of a person in the tenant: `member` without its `content_*` gives too much.
    Role(ObjectRef, SubjectRef),
    One(Relationship),
}

impl Key {
    fn of(u: &RelationshipUpdate) -> Self {
        let r = u.relationship();
        match (r.object.object_type.as_str(), r.relation.as_str()) {
            ("node", "parent") => Key::Place(r.object.clone()),
            ("node", SHARE_OFF | "editors_share_on") => Key::Share(r.object.clone()),
            (
                "tenant",
                "owner" | "admin" | "member" | "guest" | "content_viewer" | "content_commenter"
                | "content_editor",
            ) => Key::Role(r.object.clone(), r.subject.clone()),
            _ => Key::One(r.clone()),
        }
    }
}

/// The updates of an older row before those of a newer one. When the newer row states a place, a
/// role or a setting, nothing that the older one gives of it is right any more, also what the
/// newer row does not name because a row between the two would have ended it: it is deleted.
fn before_newer(
    older: Vec<RelationshipUpdate>,
    newer: &[RelationshipUpdate],
) -> Vec<RelationshipUpdate> {
    let stated: HashSet<Key> = newer
        .iter()
        .filter(|u| matches!(u, RelationshipUpdate::Touch(_)))
        .map(Key::of)
        .collect();
    older
        .into_iter()
        .map(|u| match Key::of(&u) {
            Key::One(_) => u,
            key if stated.contains(&key) => RelationshipUpdate::Delete(u.relationship().clone()),
            _ => u,
        })
        .collect()
}

/// Moves what a row that was tried before still wants to the newest pending row about the same
/// thing ([`before_newer`]). Of two updates of one relationship the last one counts. A row that
/// was never tried keeps its updates and its turn: else a later row that the engine refuses would
/// take a good revocation with it.
fn settle(pending: &mut [Pending]) -> Owners {
    let mut owners = Owners::new();
    for (i, p) in pending.iter().enumerate() {
        for u in &p.updates {
            owners.insert(Key::of(u), i);
        }
    }
    for i in (0..pending.len()).rev() {
        if pending[i].tried {
            settle_row(pending, &owners, i);
        }
    }
    owners
}

/// The newest row of each key. It stays right in a pass: an update only moves to its owner, and a
/// row that ends has no older row with the same key that was tried before.
type Owners = HashMap<Key, usize>;

/// [`settle`] for the row `i`.
fn settle_row(pending: &mut [Pending], owners: &Owners, i: usize) {
    let mut moved: HashMap<usize, Vec<RelationshipUpdate>> = HashMap::new();
    for u in std::mem::take(&mut pending[i].updates) {
        match owners.get(&Key::of(&u)) {
            Some(o) if *o > i => moved.entry(*o).or_default().push(u),
            _ => pending[i].updates.push(u),
        }
    }
    pending[i].changed |= !moved.is_empty();
    for (o, older) in moved {
        let owner = &mut pending[o];
        let mut all = before_newer(older, &owner.updates);
        all.append(&mut owner.updates);
        owner.updates = last_of_each(all);
        owner.changed = true;
        // What was tried in vain stays a hold.
        owner.tried = true;
    }
}

/// What [`send`] did with the updates of one row.
#[derive(Default)]
struct Sent {
    token: Option<ConsistencyToken>,
    /// Something of the row is in the engine now.
    progress: bool,
    /// The engine was asked. A row that only waits takes nothing of the turn.
    asked: bool,
    left: Vec<RelationshipUpdate>,
    refusal: Option<String>,
    /// The time was over and nothing was refused: what is left stays due.
    stopped: bool,
}

/// The time of one pass over the rows of a tenant.
#[derive(Clone, Copy)]
struct Turn {
    started: Instant,
    time: Duration,
}

impl Turn {
    /// Also a pass over rows that only wait ends: they ask the database.
    fn waited_too_long(self) -> bool {
        self.started.elapsed() >= self.time + WAIT_TIME
    }

    fn is_over(self) -> bool {
        self.started.elapsed() >= self.time
    }
}

fn flat(units: &[Unit]) -> Vec<RelationshipUpdate> {
    units.iter().flat_map(|u| u.updates.clone()).collect()
}

/// The content role that an update is about: the tenant and the person.
fn content_role(u: &RelationshipUpdate) -> Option<(ObjectRef, SubjectRef)> {
    let r = u.relationship();
    r.relation
        .starts_with("content_")
        .then(|| (r.object.clone(), r.subject.clone()))
}

/// Puts the delete of a person's old content role into the unit of the new one, so both are one
/// request: a step from one role to another passes a hold, and no end of a turn comes between.
fn role_steps(mut all: Vec<Unit>) -> Vec<Unit> {
    // The units are in the order of their stages, so the new roles are before the old ones.
    let mut steps = HashMap::new();
    let mut out: Vec<Unit> = Vec::with_capacity(all.len());
    for unit in all.drain(..) {
        let role = content_role(&unit.updates[0]);
        if unit.stage == Stage::DeleteNarrowing
            && let Some(step) = role.as_ref().and_then(|r| steps.get(r))
        {
            let step: &mut Unit = &mut out[*step];
            step.updates.extend(unit.updates);
            continue;
        }
        if unit.stage == Stage::TouchNarrowing
            && let Some(role) = role
        {
            steps.entry(role).or_insert(out.len());
        }
        out.push(unit);
    }
    out
}

/// Whether a unit gives a person a higher content role than before ([`role_steps`]).
fn is_step_up(unit: &Unit) -> bool {
    let rank = |u: &RelationshipUpdate| match u.relationship().relation.as_str() {
        "content_viewer" => 1,
        "content_commenter" => 2,
        "content_editor" => 3,
        _ => 0,
    };
    let (new, old) = unit.updates.split_at(1);
    unit.stage == Stage::TouchNarrowing && old.iter().any(|u| rank(u) < rank(&new[0]))
}

/// Whether a `parent` unit takes a node from one place to another (not a new or a purged node).
fn is_move(unit: &Unit) -> bool {
    let touches = |u: &RelationshipUpdate| matches!(u, RelationshipUpdate::Touch(_));
    unit.stage == Stage::Parent
        && unit.updates.iter().any(touches)
        && !unit.updates.iter().all(touches)
}

/// Whether a `parent` unit only deletes: the node is gone.
fn ends_places(unit: &Unit) -> bool {
    let deletes = |u: &RelationshipUpdate| matches!(u, RelationshipUpdate::Delete(_));
    unit.stage == Stage::Parent && unit.updates.iter().all(deletes)
}

/// The most updates of one move that stay in one request. More come from many moves of one node
/// while the engine refused them.
const LONG_MOVE: usize = 200;

/// Ends the old places of a long move in requests of their own, so that a short move is left. The
/// node has `editors_share_off` from the first request to the move itself, because an old place
/// can be what keeps its editors from sharing. A node that is gone needs none. Sends nothing more
/// after `turn`: then the old places that are left stay in the move. The error is the engine's refusal.
async fn shorten_move(
    conn: &mut PgConnection,
    tenant: TenantId,
    authz: &dyn Authz,
    unit: &mut Unit,
    turn: Turn,
) -> Result<std::result::Result<ConsistencyToken, String>> {
    let node = unit.updates[0].relationship().object.clone();
    let guard = Relationship {
        object: node.clone(),
        relation: SHARE_OFF.into(),
        subject: SubjectRef::object(ObjectRef::new("user", "*")),
    };
    let (new, old): (Vec<_>, Vec<_>) = unit
        .updates
        .iter()
        .cloned()
        .partition(|u| matches!(u, RelationshipUpdate::Touch(_)));
    let gone = new.is_empty();
    let mut token = None;
    let mut ended = 0;
    for part in old.chunks(WRITE_PART - 1) {
        if token.is_some() && turn.is_over() {
            break;
        }
        let mut request = part.to_vec();
        if !gone {
            request.insert(0, RelationshipUpdate::Touch(guard.clone()));
        }
        match authz.write(request).await {
            Ok(t) => {
                token = Some(t);
                ended += part.len();
            }
            Err(Error::EngineRefused(m)) => return Ok(Err(m)),
            Err(e) => return Err(e),
        }
    }
    // One old place stays, so it is still a move.
    let ended = ended.min(old.len().saturating_sub(1));
    unit.updates = old[ended..].iter().cloned().chain(new).collect();
    if !gone && !share_is_off(conn, tenant, &node).await? {
        unit.updates.push(RelationshipUpdate::Delete(guard));
    }
    Ok(token.ok_or_else(|| "a move without an old place".to_string()))
}

/// Whether Postgres says that the editors of a node cannot share (its own setting).
async fn share_is_off(conn: &mut PgConnection, tenant: TenantId, node: &ObjectRef) -> Result<bool> {
    let Ok(id) = node.object_id.parse::<uuid::Uuid>() else {
        return Ok(false);
    };
    let setting: Option<Option<bool>> =
        sqlx::query_scalar("select editors_can_share from nodes where tenant_id = $1 and id = $2")
            .bind(tenant.0)
            .bind(id)
            .fetch_optional(conn)
            .await?;
    Ok(setting.flatten() == Some(false))
}

/// Whether `node` is one of `above` or below one of them, or is one of `below` or above one of
/// them, as Postgres has the tree. In doubt yes.
async fn is_related(
    conn: &mut PgConnection,
    tenant: TenantId,
    node: &ObjectRef,
    above: &HashSet<ObjectRef>,
    below: &HashSet<ObjectRef>,
) -> Result<bool> {
    let ids = |nodes: &HashSet<ObjectRef>| -> std::result::Result<Vec<uuid::Uuid>, _> {
        nodes.iter().map(|o| o.object_id.parse()).collect()
    };
    let (Ok(node), Ok(above), Ok(below)) =
        (node.object_id.parse::<uuid::Uuid>(), ids(above), ids(below))
    else {
        return Ok(true);
    };
    Ok(sqlx::query_scalar(
        "with recursive up(start, id) as ( \
             select id, id from nodes where tenant_id = $1 and (id = $2 or id = any($4)) \
             union \
             select up.start, n.parent_id from up join nodes n on n.id = up.id \
             where n.tenant_id = $1 and n.parent_id is not null) \
         select exists (select 1 from up where (start = $2 and id = any($3)) \
             or (id = $2 and start = any($4)))",
    )
    .bind(tenant.0)
    .bind(node)
    .bind(above)
    .bind(below)
    .fetch_one(conn)
    .await?)
}

/// Whether Postgres still has all these nodes.
async fn all_exist(
    conn: &mut PgConnection,
    tenant: TenantId,
    nodes: &HashSet<ObjectRef>,
) -> Result<bool> {
    let ids: Vec<uuid::Uuid> = nodes
        .iter()
        .filter_map(|o| o.object_id.parse().ok())
        .collect();
    let found: i64 =
        sqlx::query_scalar("select count(*) from nodes where tenant_id = $1 and id = any($2)")
            .bind(tenant.0)
            .bind(&ids)
            .fetch_one(conn)
            .await?;
    Ok(found == nodes.len() as i64)
}

/// Those of `nodes` that are below one of `above`, as Postgres has the tree.
async fn nodes_below(
    conn: &mut PgConnection,
    tenant: TenantId,
    nodes: impl Iterator<Item = &ObjectRef>,
    above: &HashSet<ObjectRef>,
) -> Result<HashSet<ObjectRef>> {
    let ids = |o: &ObjectRef| o.object_id.parse::<uuid::Uuid>().ok();
    let nodes: HashMap<uuid::Uuid, &ObjectRef> = nodes.filter_map(|o| Some((ids(o)?, o))).collect();
    if nodes.is_empty() || above.is_empty() {
        return Ok(HashSet::new());
    }
    let below: Vec<uuid::Uuid> = sqlx::query_scalar(
        "with recursive up(start, id) as ( \
             select id, parent_id from nodes where tenant_id = $1 and id = any($2) \
             union \
             select up.start, n.parent_id from up join nodes n on n.id = up.id \
             where n.tenant_id = $1) \
         select distinct start from up where id = any($3)",
    )
    .bind(tenant.0)
    .bind(nodes.keys().copied().collect::<Vec<_>>())
    .bind(above.iter().filter_map(ids).collect::<Vec<_>>())
    .fetch_all(conn)
    .await?;
    Ok(below.iter().map(|id| nodes[id].clone()).collect())
}

/// What is left of a move, and the token of what was written. `None`: the engine refused it all.
type Moved = std::result::Result<(ConsistencyToken, Vec<RelationshipUpdate>), String>;

/// Sends the move of one node while a refused `editors_share_off` or another refused move holds
/// (see the module docs).
async fn send_move(
    conn: &mut PgConnection,
    tenant: TenantId,
    authz: &dyn Authz,
    unit: &Unit,
    (hold, below_nowhere): (&Hold, bool),
    newest: Option<&ConsistencyToken>,
) -> Result<Moved> {
    let node = unit.updates[0].relationship().object.clone();
    // Below a node that is still elsewhere or nowhere, or with such a node or its old place below
    // it, the new place is not what Postgres says.
    let below: HashSet<_> = hold.moved.union(&hold.left).cloned().collect();
    // When an old place is purged, Postgres does not know any more what is above it.
    let elsewhere = below_nowhere
        || (!hold.moved.is_empty()
            && (is_related(&mut *conn, tenant, &node, &hold.moved, &below).await?
                || !all_exist(&mut *conn, tenant, &hold.left).await?));
    let missing = &hold.share;
    let guarded = hold.revoked
        || !missing.is_empty() && is_related(&mut *conn, tenant, &node, missing, missing).await?;
    if !elsewhere && !guarded {
        return match authz.write(unit.updates.clone()).await {
            Ok(t) => Ok(Ok((t, Vec::new()))),
            Err(Error::EngineRefused(m)) => Ok(Err(m)),
            Err(e) => Err(e),
        };
    }
    // With the guard the people who edit the node cannot share it, whatever the old and the new
    // place say. It stays when Postgres has the setting on the node itself; else it goes with the
    // rest of the row.
    let guard = Relationship {
        object: node.clone(),
        relation: SHARE_OFF.into(),
        subject: SubjectRef::object(ObjectRef::new("user", "*")),
    };
    let stays = share_is_off(&mut *conn, tenant, &node).await?;
    let (mut new, old): (Vec<_>, Vec<_>) = unit
        .updates
        .iter()
        .cloned()
        .partition(|u| matches!(u, RelationshipUpdate::Touch(_)));
    let mut request = old.clone();
    if !elsewhere {
        // The whole move. Else the node only leaves its old place, and other moves do not wait for
        // it any more: so two moves never wait for each other.
        request.append(&mut new);
    }
    request.push(RelationshipUpdate::Touch(guard.clone()));
    let refusal = match authz.write(request).await {
        Ok(t) => {
            new.extend((!stays).then_some(RelationshipUpdate::Delete(guard)));
            return Ok(Ok((t, new)));
        }
        Err(Error::EngineRefused(m)) => m,
        Err(e) => return Err(e),
    };
    // Without a guard at least the old place goes, when it does not keep the editors of the node
    // from sharing. The setting is one for all users, so any user shows it.
    let anybody = SubjectRef::object(ObjectRef::new("user", uuid::Uuid::nil().to_string()));
    // As fresh as the last write of this pass, which Postgres does not have yet.
    let token = match newest {
        Some(t) => Some(t.clone()),
        None => latest_token(&mut *conn, tenant).await?,
    };
    if authz
        .check(&anybody, "editors_cannot_share", &node, token.as_ref())
        .await?
    {
        return Ok(Err(refusal));
    }
    let touches = |u: &&RelationshipUpdate| matches!(u, RelationshipUpdate::Touch(_));
    let new = unit.updates.iter().filter(touches).cloned().collect();
    match authz.write(old).await {
        Ok(t) => Ok(Ok((t, new))),
        Err(Error::EngineRefused(m)) => Ok(Err(m)),
        Err(e) => Err(e),
    }
}

/// Sends the updates of one row. When the engine refuses them, sends everything that it takes,
/// stage by stage and by halves, in the order of [`super::batch`]. With a `hold`, or from the
/// moment that a touch that takes rights away is refused, sends only what cannot give more than
/// anybody meant (see the module docs). Sends nothing more after `turn`, but always one request.
/// `attempts` counts the tries before. An error means that the engine is away: nothing is known
/// about the row, and the whole row is tried again.
async fn send(
    conn: &mut PgConnection,
    tenant: TenantId,
    authz: &dyn Authz,
    (updates, attempts): (Vec<RelationshipUpdate>, i32),
    mut hold: Hold,
    turn: Turn,
    newest: Option<&ConsistencyToken>,
) -> Result<Sent> {
    let mut sent = Sent::default();
    let mut requests = 0;
    if updates.is_empty() || (!hold.any() && updates.len() <= WRITE_PART) {
        requests += 1;
        sent.asked = true;
        let progress = !updates.is_empty();
        match authz.write(updates.clone()).await {
            Ok(t) => {
                sent.token = Some(t);
                sent.progress = progress;
                return Ok(sent);
            }
            Err(Error::EngineRefused(m)) => sent.refusal = Some(m),
            Err(e) => return Err(e),
        }
    }
    let mut all = role_steps(units(updates));
    // The nodes whose new place is below a node that is nowhere. They wait for it: it goes before
    // what is below it, so no two wait for each other.
    let places = all.iter().filter(|u| u.stage == Stage::Parent);
    let objects = places.map(|u| &u.updates[0].relationship().object);
    let below_nowhere = nodes_below(&mut *conn, tenant, objects, &hold.nowhere).await?;
    for i in 0..all.len() {
        let goes = is_move(&all[i])
            || (ends_places(&all[i]) && hold.share.is_empty() && hold.moved.is_empty());
        if !goes || all[i].updates.len() <= LONG_MOVE {
            continue;
        }
        requests += 1;
        sent.asked = true;
        match shorten_move(&mut *conn, tenant, authz, &mut all[i], turn).await? {
            Ok(t) => {
                sent.token = Some(t);
                sent.progress = true;
            }
            Err(m) => sent.refusal = Some(m),
        }
        if turn.is_over() && sent.refusal.is_none() {
            sent.left = flat(&all);
            sent.stopped = true;
            return Ok(sent);
        }
    }
    let mut refusals = 0;
    // A stack: one stage after the other, and the first half of a refused part before the second.
    // With each part: whether it is the first one of its stage. That one is half as long after
    // each try, and what was refused goes to the end of its stage. So also an engine that takes
    // all the time for one refusal gets every update alone at last.
    let mut todo: Vec<(bool, Vec<Unit>)> = Vec::new();
    for stage in all.chunk_by(|a, b| a.stage == b.stage) {
        let half = stage.len() >> attempts.clamp(0, 30);
        let (first, rest) = stage.split_at(half.clamp(1, WRITE_PART.min(stage.len())));
        todo.push((true, first.to_vec()));
        todo.extend(rest.chunks(WRITE_PART).map(|part| (false, part.to_vec())));
    }
    todo.reverse();
    let mut last: Vec<RelationshipUpdate> = Vec::new();
    while let Some((first_part, part)) = todo.pop() {
        let over = requests > 0 && turn.is_over();
        if over && sent.refusal.is_none() {
            sent.left.extend(flat(&part));
            sent.left
                .extend(todo.iter().rev().flat_map(|(_, p)| flat(p)));
            sent.stopped = true;
            break;
        }
        let part = if hold.any() {
            let (go, wait): (Vec<Unit>, Vec<Unit>) =
                part.into_iter().partition(|u| match u.stage {
                    Stage::TouchNarrowing => !hold.revoked || !is_step_up(u),
                    Stage::DeleteGranting => true,
                    // A purge waits for every refused move, not only for one that has to do with
                    // it: what is below the purged node in the engine only, Postgres cannot say.
                    Stage::Parent => {
                        is_move(u)
                            || (hold.share.is_empty()
                                && (!hold.revoked || ends_places(u))
                                && hold.moved.is_empty()
                                && !below_nowhere.contains(&u.updates[0].relationship().object))
                    }
                    Stage::TouchGranting | Stage::DeleteNarrowing => false,
                });
            sent.left.extend(flat(&wait));
            go
        } else {
            part
        };
        let Some(first) = part.first() else {
            continue;
        };
        let stage = first.stage;
        // A refused row is set aside, so its end is not the next turn. After the time each stage
        // still gets one request: a slow refusal must not keep the revocations of the row.
        if refusals >= MAX_REFUSALS || (over && !first_part) {
            let left = flat(&part);
            hold.add(&left);
            sent.left.extend(left);
            continue;
        }
        requests += 1;
        sent.asked = true;
        let one_by_one = hold.any();
        let answer = if stage == Stage::Parent && one_by_one && is_move(first) {
            if part.len() > 1 {
                // One move after the other: each has its own guard.
                let moves = part.into_iter().enumerate().rev();
                todo.extend(moves.map(|(i, u)| (first_part && i == 0, vec![u])));
                requests -= 1;
                continue;
            }
            let newest = sent.token.as_ref().or(newest);
            let node = &first.updates[0].relationship().object;
            let hold = (&hold, below_nowhere.contains(node));
            send_move(&mut *conn, tenant, authz, first, hold, newest).await?
        } else {
            match authz.write(flat(&part)).await {
                Ok(t) => Ok((t, Vec::new())),
                Err(Error::EngineRefused(m)) => Err(m),
                Err(e) => return Err(e),
            }
        };
        match answer {
            Ok((t, left)) => {
                sent.token = Some(t);
                // The new role of a refused step stays in the row: no progress, or the row would
                // be tried in every round.
                sent.progress |= !last.contains(&first.updates[0]);
                sent.left.extend(left);
            }
            Err(m) => {
                sent.refusal = Some(m);
                if let [one] = part.as_slice()
                    && stage == Stage::TouchNarrowing
                    && one.updates.len() > 1
                {
                    // Perhaps only the end of the old role is refused: the new one alone. The row
                    // keeps both, so the next try is the whole step again.
                    last.extend(one.updates.iter().cloned());
                    let updates = one.updates[..1].to_vec();
                    todo.push((true, vec![Unit { stage, updates }]));
                } else if part.len() == 1 || turn.is_over() {
                    refusals += 1;
                    let left = flat(&part);
                    hold.add(&left);
                    last.extend(left);
                } else {
                    let (first, second) = part.split_at(part.len() / 2);
                    todo.push((false, second.to_vec()));
                    todo.push((false, first.to_vec()));
                }
            }
        }
    }
    sent.left.extend(last);
    Ok(sent)
}

/// A pending row and what this pass does with it.
#[derive(Debug)]
struct Pending {
    id: i64,
    /// The updates that are still to do.
    updates: Vec<RelationshipUpdate>,
    attempts: i32,
    /// Its next try is later.
    parked: bool,
    /// It was tried before, or has updates of such a row. Also true for a row that somebody made
    /// due by hand.
    tried: bool,
    /// `updates` differs from the stored updates.
    changed: bool,
    end: End,
}

impl Pending {
    fn read(row: &sqlx::postgres::PgRow) -> Result<Self> {
        let id: i64 = row.get("id");
        Ok(Self {
            id,
            updates: serde_json::from_value(row.get("updates"))
                .map_err(|e| Error::Internal(format!("authz outbox row {id}: bad updates: {e}")))?,
            attempts: row.get("attempts"),
            parked: row.get("parked"),
            tried: row.get("tried"),
            changed: false,
            end: End::Open,
        })
    }
}

/// The key of an update as text. [`KEY_NAME`] makes the same text in the database.
fn key_name(u: &RelationshipUpdate) -> String {
    let r = u.relationship();
    let (object, subject) = (&r.object.object_id, &r.subject.object.object_id);
    match Key::of(u) {
        Key::Place(_) => format!("{object} place"),
        Key::Share(_) => format!("{object} share"),
        Key::Role(..) => format!("{object} role {subject}"),
        Key::One(_) => format!("{object} {} {subject}", r.relation),
    }
}

/// [`key_name`] of the relationship `r` (a `jsonb`).
const KEY_NAME: &str = "case \
     when r #>> '{object,object_type}' = 'node' and r ->> 'relation' = 'parent' \
         then (r #>> '{object,object_id}') || ' place' \
     when r #>> '{object,object_type}' = 'node' and r ->> 'relation' in \
         ('editors_share_off', 'editors_share_on') \
         then (r #>> '{object,object_id}') || ' share' \
     when r #>> '{object,object_type}' = 'tenant' and r ->> 'relation' in \
         ('owner', 'admin', 'member', 'guest', \
          'content_viewer', 'content_commenter', 'content_editor') \
         then (r #>> '{object,object_id}') || ' role ' || (r #>> '{subject,object,object_id}') \
     else (r #>> '{object,object_id}') || ' ' || (r ->> 'relation') || ' ' \
         || (r #>> '{subject,object,object_id}') end";

/// Locks and reads the rows of a tenant that `filter` takes (`$2` is the row ID, `$3` is `names`),
/// in their order.
async fn select_rows(
    conn: &mut PgConnection,
    filter: &str,
    (tenant, id): (TenantId, i64),
    names: Vec<String>,
    locked: Locked,
) -> Result<Vec<sqlx::postgres::PgRow>> {
    let sql = format!(
        "select id, updates, applied_at is not null as applied, zed_token, attempts, \
         coalesce(retry_at > now(), false) as parked, \
         {TRIED} as tried \
         from authz_outbox where tenant_id = $1 and $3::text[] is not null \
         and ({filter}) order by id for update{}",
        if locked == Locked::Leave {
            " nowait"
        } else {
            ""
        }
    );
    Ok(sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(tenant.0)
        .bind(id)
        .bind(names)
        .fetch_all(conn)
        .await?)
}

/// The most rows after a pass whose moves and limits a late try takes into account.
const LATER_ROWS: i64 = 2000;

/// What the rows after `id` that were never tried move, limit or take away: their moves, their
/// deletes and the touches that take rights away. `None`: too many.
async fn later_hold(conn: &mut PgConnection, tenant: TenantId, id: i64) -> Result<Option<Hold>> {
    let rows: Vec<serde_json::Value> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "select jsonb_agg(u) from authz_outbox o, jsonb_array_elements(o.updates) u \
         where o.tenant_id = $1 and o.id > $2 and o.applied_at is null and not {TRIED} \
         and (u -> 'Delete' is not null \
         or u -> 'Touch' ->> 'relation' = 'parent' or u -> 'Touch' ->> 'relation' = any($3)) \
         group by o.id limit $4"
    )))
    .bind(tenant.0)
    .bind(id)
    .bind(&NARROWING[..])
    .bind(LATER_ROWS + 1)
    .fetch_all(conn)
    .await?;
    if rows.len() as i64 > LATER_ROWS {
        return Ok(None);
    }
    let mut hold = Hold::default();
    for row in rows {
        let updates: Vec<RelationshipUpdate> =
            serde_json::from_value(row).map_err(|e| Error::Internal(e.to_string()))?;
        hold.add(&updates);
    }
    Ok(Some(hold))
}

/// The newest row after `id` of each key in `names`, of the rows that were never tried, and the
/// [`later_hold`]. One row per key is enough, so the backlog of the tenant is not read. `None`:
/// not found within [`OWNERS_TIME`].
async fn owners(
    conn: &mut PgConnection,
    tenant: TenantId,
    id: i64,
    names: Vec<String>,
    locked: Locked,
) -> Result<Option<(Vec<Pending>, Hold)>> {
    let filter = format!(
        "id in (select max(o.id) from authz_outbox o, jsonb_array_elements(o.updates) u, \
         lateral (select coalesce(u -> 'Touch', u -> 'Delete') as r) x, \
         lateral (select {KEY_NAME} as name) k \
         where o.tenant_id = $1 and o.id > $2 and o.applied_at is null and not {TRIED} \
         and k.name in (select unnest($3::text[])) group by k.name)"
    );
    let before: String = sqlx::query_scalar("select current_setting('statement_timeout')")
        .fetch_one(&mut *conn)
        .await?;
    let limit = "select set_config('statement_timeout', $1, true)";
    sqlx::query("savepoint ruum_owners")
        .execute(&mut *conn)
        .await?;
    sqlx::query(limit)
        .bind(format!("{}ms", OWNERS_TIME.as_millis()))
        .execute(&mut *conn)
        .await?;
    let found = async {
        let rows = select_rows(&mut *conn, &filter, (tenant, id), names, locked).await?;
        Ok((rows, later_hold(&mut *conn, tenant, id).await?))
    }
    .await;
    match found {
        Ok((rows, hold)) => {
            sqlx::query(limit).bind(before).execute(&mut *conn).await?;
            let rows = rows.iter().map(Pending::read).collect::<Result<_>>()?;
            Ok(hold.map(|hold| (rows, hold)))
        }
        // query_canceled: the limit of the search. The rollback also ends the setting.
        Err(e) if is_late(&e) => {
            sqlx::query("rollback to savepoint ruum_owners")
                .execute(&mut *conn)
                .await?;
            tracing::warn!(%tenant, "the later authz outbox rows were not found in time");
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

#[derive(Debug, PartialEq)]
enum End {
    /// Not sent in this pass, or sent in part before the time was over.
    Open,
    Applied,
    /// Tried in this pass: the reason that it waits.
    Waits(String),
}

/// Whether another transaction changed a row after the pass began to read (`serialization_failure`).
fn is_changed(e: &Error) -> bool {
    matches!(e, Error::Database(sqlx::Error::Database(d)) if d.code().as_deref() == Some("40001"))
}

/// Whether the time of a statement was over (`statement_timeout`).
fn is_late(e: &Error) -> bool {
    matches!(e, Error::Database(sqlx::Error::Database(d)) if d.code().as_deref() == Some("57014"))
}

/// Whether to wait for the rows of a tenant that another transaction works on.
#[derive(Clone, Copy, PartialEq)]
enum Locked {
    Wait,
    /// Fail (see [`is_locked`]).
    Leave,
}

fn is_locked(e: &Error) -> bool {
    matches!(e, Error::Database(sqlx::Error::Database(d)) if d.code().as_deref() == Some("55P03"))
}

/// Applies the pending rows of the tenant up to `id`, in order (see the module docs for a row
/// that the engine refuses). Sends nothing more after `time`, but always one request.
async fn apply_rows(
    conn: &mut PgConnection,
    authz: &dyn Authz,
    tenant: TenantId,
    id: i64,
    time: Duration,
    locked: Locked,
) -> std::result::Result<Applied, ApplyFailure> {
    // The time covers the reads too.
    let turn = Turn {
        started: Instant::now(),
        time,
    };
    // Later rows are not sent. Those that were tried before count for the hold.
    let rows = select_rows(
        &mut *conn,
        &format!("id = $2 or (applied_at is null and (id < $2 or {TRIED}))"),
        (tenant, id),
        Vec::new(),
        locked,
    )
    .await?;
    if !rows.iter().any(|r| r.get::<i64, _>("id") == id) {
        return Err(Error::not_found("authz outbox row").into());
    }
    let mut out = Applied {
        token: None,
        rows: 0,
        refused: Vec::new(),
    };
    let mut pending: Vec<Pending> = Vec::with_capacity(rows.len());
    for row in rows {
        if row.get::<bool, _>("applied") {
            out.token = row
                .get::<Option<String>, _>("zed_token")
                .map(ConsistencyToken);
            continue;
        }
        pending.push(Pending::read(&row)?);
    }
    let changed_rights = changed_rights(pending.iter().flat_map(|p| &p.updates));
    // Any later row can own what a row tried before still wants ([`settle`]). When they are not
    // found in time, no such row is sent in this pass; the rows that were never tried go on, so
    // the backlog gets shorter and the search faster.
    let names: HashSet<String> = pending
        .iter()
        .filter(|p| p.tried && p.id <= id)
        .flat_map(|p| p.updates.iter().map(key_name))
        .collect();
    let mut blind = false;
    // What the rows after this pass move or limit. They are committed, so a late try must not give
    // what they take away; they were never tried, so they hold nothing else.
    let mut beyond = Hold::default();
    if !names.is_empty() {
        match owners(&mut *conn, tenant, id, names.into_iter().collect(), locked).await? {
            Some((later, hold)) => {
                pending.extend(later);
                beyond = hold;
            }
            None => blind = true,
        }
        pending.sort_by_key(|p| p.id);
    }
    let mut irregular = pending.iter().any(|p| p.tried);
    let mut held = Hold::of(&pending).any();
    let owners = settle(&mut pending);
    // A hold ended, or a row that waited got something applied: every waiting row is due.
    let mut woke = false;
    // The newest token of this pass.
    let mut newest: Option<ConsistencyToken> = None;
    // The hold is read again only after something changed: a pass can have very many rows that
    // only wait.
    let mut sent_one = false;
    let mut changed = true;
    let mut soon = false;
    for i in 0..pending.len() {
        if changed {
            let now = Hold::of(&pending).any();
            woke |= held && !now;
            held = now;
            changed = false;
        }
        let p = &mut pending[i];
        if p.id > id {
            break;
        }
        if p.changed && p.updates.is_empty() {
            // Later rows took all of it over: it ends below.
            continue;
        }
        if (p.parked && !woke) || (blind && p.tried) {
            continue;
        }
        if (sent_one && turn.is_over()) || turn.waited_too_long() {
            break;
        }
        changed = true;
        // Of the older and the later rows: an older one must not give what a later one limits,
        // also when the older one is due first. [`send`] sees to the limits of the row itself.
        let (older, later) = (&pending[..i], &pending[i + 1..]);
        let tried = Hold::of(older.iter().chain(later));
        let mut hold = tried.clone();
        if pending[i].tried {
            let new: Vec<_> = later.iter().filter(|p| !p.tried).collect();
            for p in new {
                hold.add(&p.updates);
            }
            hold.join(&beyond);
            // Those rows go in this pass or the next one: then this row is due again.
            soon |= hold != tried;
        }
        let p = &mut pending[i];
        let updates = (std::mem::take(&mut p.updates), p.attempts);
        let sent = send(
            &mut *conn,
            tenant,
            authz,
            updates,
            hold,
            turn,
            newest.as_ref(),
        )
        .await
        .map_err(|error| ApplyFailure {
            row: Some(p.id),
            error,
        })?;
        sent_one |= sent.asked;
        newest = sent.token.or(newest);
        woke |= p.tried && sent.progress;
        p.updates = sent.left;
        p.changed = true;
        if p.updates.is_empty() {
            let token = mark_applied(&mut *conn, tenant, p.id, newest.as_ref()).await?;
            p.end = End::Applied;
            out.rows += 1;
            if p.id == id {
                out.token = token;
            }
            continue;
        }
        irregular = true;
        if sent.stopped {
            break;
        }
        p.tried = true;
        p.attempts += 1;
        p.end = End::Waits(match sent.refusal {
            Some(m) => {
                out.refused
                    .push((p.id, p.attempts, p.updates.len(), m.clone()));
                format!("refused: {m}")
            }
            None => "waits: for another row that the engine refused".to_string(),
        });
        // Now the later rows can own what is left of this one.
        settle_row(&mut pending, &owners, i);
    }
    woke |= soon;
    woke |= held && !Hold::of(&pending).any();
    for p in pending {
        if p.end == End::Applied || !p.changed {
            continue;
        }
        if p.updates.is_empty() {
            let token = mark_applied(&mut *conn, tenant, p.id, newest.as_ref()).await?;
            out.rows += 1;
            if p.id == id {
                out.token = token;
            }
            continue;
        }
        let left = serde_json::to_value(&p.updates).map_err(|e| Error::Internal(e.to_string()))?;
        // A row that took over what was tried in vain is a row that was tried, also in the next
        // pass: it holds, and nobody sends the rows between as if there was no limit.
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "update authz_outbox set updates = $3, \
             attempts = case when $4 then greatest(attempts, 1) else attempts end, \
             last_error = case when $4 and not {TRIED} then 'waits: for what an older row left' \
             else last_error end \
             where tenant_id = $1 and id = $2"
        )))
        .bind(tenant.0)
        .bind(p.id)
        .bind(left)
        .bind(p.tried)
        .execute(&mut *conn)
        .await?;
        if let End::Waits(why) = p.end {
            sqlx::query(
                "update authz_outbox set attempts = $3, last_error = $4, \
                 retry_at = now() + make_interval(secs => $5) where tenant_id = $1 and id = $2",
            )
            .bind(tenant.0)
            .bind(p.id)
            .bind(p.attempts)
            .bind(why)
            .bind(backoff_seconds(p.attempts) as f64)
            .execute(&mut *conn)
            .await?;
        }
    }
    if woke {
        // The waiting rows have times of their own. By those times an older grant could be due
        // minutes before the later row that takes it away.
        sqlx::query(
            "update authz_outbox set retry_at = null \
             where tenant_id = $1 and applied_at is null and retry_at is not null",
        )
        .bind(tenant.0)
        .execute(&mut *conn)
        .await?;
    }
    if irregular && let Some(token) = &newest {
        // Other requests read the token of the newest applied row ([`latest_token`]). What this
        // pass wrote for an older row, or for a row that still waits, must be in that token too.
        sqlx::query(
            "update authz_outbox set zed_token = $2 where tenant_id = $1 and id = \
             (select id from authz_outbox where tenant_id = $1 and applied_at is not null \
              order by id desc limit 1)",
        )
        .bind(tenant.0)
        .bind(&token.0)
        .execute(&mut *conn)
        .await?;
    }
    if (out.rows > 0 || irregular)
        && let Some(nodes) = changed_rights
    {
        // The gateways heard of the change when it was committed. What they asked since then got
        // the rights of before: the checks see the change only from here on (card GW-FEED).
        crate::gateway_invalidations::postgres::record_applied_rights(&mut *conn, tenant, &nodes)
            .await?;
    }
    Ok(out)
}

/// The nodes on which `updates` can change what a person may open; empty: on any node. `None`:
/// on none, because they only put new nodes into the tree.
fn changed_rights<'a>(
    updates: impl Iterator<Item = &'a RelationshipUpdate>,
) -> Option<Vec<uuid::Uuid>> {
    let mut nodes = HashSet::new();
    let mut any = false;
    for update in updates {
        if matches!(update, RelationshipUpdate::Touch(r) if r.relation == "parent") {
            continue;
        }
        let object = &update.relationship().object;
        match object.object_id.parse() {
            Ok(id) if object.object_type == "node" => {
                nodes.insert(id);
            }
            _ => any = true,
        }
    }
    if any {
        return Some(Vec::new());
    }
    (!nodes.is_empty()).then(|| nodes.into_iter().collect())
}

/// Marks a row applied. A row that wrote nothing gets the token that counted before it: the
/// previous release reads the token of the newest applied row, also when it has none. Returns the
/// token of the row.
async fn mark_applied(
    conn: &mut PgConnection,
    tenant: TenantId,
    id: i64,
    token: Option<&ConsistencyToken>,
) -> Result<Option<ConsistencyToken>> {
    let token = match token {
        Some(t) => Some(t.clone()),
        None => latest_token(&mut *conn, tenant).await?,
    };
    sqlx::query(
        "update authz_outbox set applied_at = now(), zed_token = $3, attempts = attempts + 1, \
         last_error = null, retry_at = null where tenant_id = $1 and id = $2",
    )
    .bind(tenant.0)
    .bind(id)
    .bind(token.as_ref().map(|t| t.0.as_str()))
    .execute(conn)
    .await?;
    Ok(token)
}

/// Logs the rows that the engine refused. Always an error: a refusal is a defect of the row or of
/// the schema, never a passing state.
fn log_refused(tenant: TenantId, done: &Applied) {
    for (row, attempts, left, message) in &done.refused {
        tracing::error!(
            %tenant, outbox_id = row, attempts, updates_left = left, error = %message,
            "the engine refused an authz outbox row; it is set aside and tried again later"
        );
    }
}

/// Records a failed attempt on a pending row, of which nothing was refused ([`AWAY`]); a row that was
/// refused before keeps its reason. Returns the attempts of the row so far (`None`
/// when the row is not pending).
pub async fn record_failure(
    conn: &mut PgConnection,
    tenant: TenantId,
    id: i64,
    error: &str,
) -> Result<Option<i32>> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "update authz_outbox set attempts = attempts + 1, \
         last_error = case when {TRIED} then last_error else $3 end \
         where tenant_id = $1 and id = $2 and applied_at is null returning attempts"
    )))
    .bind(tenant.0)
    .bind(id)
    .bind(format!("{AWAY}{error}"))
    .fetch_optional(conn)
    .await?)
}

/// Records a failure of [`apply_rows`] on its own transaction: on the row that the engine
/// refused, or on `fallback` when the failure was not the engine's. Logs it, at error level from
/// [`STUCK_ATTEMPTS`] on.
async fn note_failure(pool: &PgPool, tenant: TenantId, fallback: i64, f: &ApplyFailure) {
    let row = f.row.unwrap_or(fallback);
    let msg = f.error.to_string();
    let attempts = async {
        let mut tx = pool.begin().await?;
        set_tenant(&mut tx, tenant).await?;
        let n = record_failure(&mut tx, tenant, row, &msg).await?;
        tx.commit().await?;
        Ok::<_, Error>(n)
    }
    .await;
    match attempts {
        Ok(Some(n)) if n >= STUCK_ATTEMPTS => tracing::error!(
            %tenant, outbox_id = row, attempts = n, error = %msg,
            "authz outbox row is stuck; it holds back the later rows of its tenant"
        ),
        Ok(n) => tracing::warn!(
            %tenant, outbox_id = row, attempts = ?n, error = %msg,
            "authz outbox apply failed; the worker retries"
        ),
        Err(e) => tracing::warn!(
            %tenant, outbox_id = row, error = %msg, record_error = %e,
            "authz outbox apply failed and the failure could not be recorded"
        ),
    }
}

/// Applies outbox rows right after the commit of the write that enqueued them, on new
/// transactions of `pool`. Tries again [`AFTER_COMMIT_RETRIES`] times, so a short engine hiccup
/// does not leave a revocation to the worker. Returns the ZedToken of the last row, or `None`
/// when the engine failed or refused the last row: the row stays pending for the worker, and the
/// failure is logged and recorded on the row that failed.
pub async fn apply_after_commit(
    pool: &PgPool,
    authz: &dyn Authz,
    tenant: TenantId,
    ids: &[i64],
) -> Option<ConsistencyToken> {
    let last = *ids.iter().max()?;
    let mut failure = None;
    for attempt in 0..=AFTER_COMMIT_RETRIES {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(if attempt == 1 { 50 } else { 200 })).await;
        }
        let res = async {
            let mut tx = pool.begin().await?;
            set_tenant(&mut tx, tenant).await?;
            let done = apply_rows(&mut tx, authz, tenant, last, PASS_TIME, Locked::Wait).await?;
            tx.commit().await?;
            Ok::<_, ApplyFailure>(done)
        }
        .await;
        match res {
            Ok(done) => {
                log_refused(tenant, &done);
                return done.token;
            }
            Err(f) => failure = Some(f),
        }
    }
    if let Some(f) = failure {
        note_failure(pool, tenant, last, &f).await;
    }
    None
}

async fn set_tenant(conn: &mut PgConnection, tenant: TenantId) -> Result<()> {
    sqlx::query("select set_config('ruum.tenant_id', $1, true)")
        .bind(tenant.0.to_string())
        .execute(conn)
        .await?;
    Ok(())
}

/// The newest applied ZedToken of the tenant, for read-after-write consistency. `conn` must be
/// in a transaction that has set `ruum.tenant_id` to `tenant` (or `ruum.system`): under
/// row-level security it sees no row otherwise and answers `None`. Use [`PgFreshness`]. A row
/// without a token does not count: it wrote nothing, and it must not hide the token of an older
/// row.
pub async fn latest_token(
    conn: &mut PgConnection,
    tenant: TenantId,
) -> Result<Option<ConsistencyToken>> {
    let t: Option<String> = sqlx::query_scalar(
        "select zed_token from authz_outbox where tenant_id = $1 and applied_at is not null \
         and zed_token is not null order by id desc limit 1",
    )
    .bind(tenant.0)
    .fetch_optional(conn)
    .await?
    .flatten();
    Ok(t.map(ConsistencyToken))
}

/// The [`super::Freshness`] of the Postgres stores: the newest applied ZedToken of the tenant
/// from `authz_outbox`, read in a transaction that sets `ruum.tenant_id` (row-level security),
/// with the index `authz_outbox_token_idx`. An error fails the request.
#[derive(Clone, Debug)]
pub struct PgFreshness {
    pool: PgPool,
}

impl PgFreshness {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait::async_trait]
impl super::Freshness for PgFreshness {
    async fn tenant_token(&self, tenant: TenantId) -> Result<Option<ConsistencyToken>> {
        let mut tx = self.pool.begin().await?;
        set_tenant(&mut tx, tenant).await?;
        let t = latest_token(&mut tx, tenant).await?;
        tx.commit().await?;
        Ok(t)
    }
}

/// The pending rows of all tenants, for health checks, metrics and alerts.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct PendingStats {
    /// Rows not applied yet.
    pub count: i64,
    /// The age of the oldest pending row in seconds (0 when nothing is pending). Alert when it
    /// stays above a few seconds: revocations are not effective in the engine yet.
    pub oldest_age_seconds: f64,
    /// The most failed attempts of one pending row (a row at [`STUCK_ATTEMPTS`] or more is stuck).
    pub max_attempts: i32,
    /// Rows that the engine refused, and rows that wait behind them.
    pub set_aside: i64,
}

/// The [`PendingStats`] of the outbox (system mode).
pub async fn pending_stats(pool: &PgPool) -> Result<PendingStats> {
    let mut tx = pool.begin().await?;
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await?;
    // The worker reads this between two rounds: it must not wait long.
    sqlx::query("select set_config('statement_timeout', $1, true)")
        .bind(format!("{}ms", PASS_TIME.as_millis()))
        .execute(&mut *tx)
        .await?;
    let (count, oldest_age_seconds, max_attempts, set_aside): (i64, f64, i32, i64) =
        sqlx::query_as(
            "select count(*), \
         coalesce(extract(epoch from now() - min(created_at)), 0)::float8, \
         coalesce(max(attempts), 0), count(retry_at) \
         from authz_outbox where applied_at is null",
        )
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(PendingStats {
        count,
        oldest_age_seconds,
        max_attempts,
        set_aside,
    })
}

/// The number of rows that are not applied yet (all tenants). For health checks and tests.
pub async fn pending_count(pool: &PgPool) -> Result<i64> {
    let mut tx = pool.begin().await?;
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await?;
    let n: i64 = sqlx::query_scalar("select count(*) from authz_outbox where applied_at is null")
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(n)
}

/// Applies up to `limit` due rows of every tenant, oldest first, tenant by tenant. Returns how
/// many rows were applied. A tenant whose rows fail keeps them for the next round (its later rows
/// wait, to keep the order), and it never takes the turn of another tenant: the bound counts the
/// rows of one tenant, not of all (RELIABILITY-4). Rows with a `retry_at` in the future are not
/// due.
pub async fn apply_pending(pool: &PgPool, authz: &dyn Authz, limit: i64) -> Result<usize> {
    apply_pending_within(pool, authz, limit, PASS_TIME).await
}

/// [`apply_pending`] with the time after which a tenant's turn ends.
async fn apply_pending_within(
    pool: &PgPool,
    authz: &dyn Authz,
    limit: i64,
    time: Duration,
) -> Result<usize> {
    static NEXT: Mutex<uuid::Uuid> = Mutex::new(uuid::Uuid::nil());
    // Once around all tenants with pending rows. Each round starts after the tenant that was the
    // first one of the round before.
    let start = *NEXT.lock().expect("outbox tenants");
    let (mut after, mut wrapped) = (start, false);
    let mut first = true;
    let mut applied = 0usize;
    loop {
        let mut page = pending_tenants(pool, after).await?;
        let mut done = page.len() < TENANTS_PER_PAGE as usize;
        if wrapped {
            done |= page.iter().any(|t| *t >= start);
            page.retain(|t| *t <= start);
        }
        after = page.last().copied().unwrap_or(after);
        if let Some(t) = page.first().filter(|_| first) {
            *NEXT.lock().expect("outbox tenants") = *t;
            first = false;
        }
        // Some tenants at the same time, so one that takes long does not keep the others.
        let page = Mutex::new(page.into_iter());
        let lane = || async {
            let mut applied = 0;
            loop {
                let next = page.lock().expect("outbox tenants").next();
                let Some(tenant) = next else {
                    return applied;
                };
                applied += tenant_turn(pool, authz, TenantId(tenant), limit, time).await;
            }
        };
        let (a, b, c) = tokio::join!(lane(), lane(), lane());
        applied += a + b + c;
        if done && (wrapped || start.is_nil()) {
            return Ok(applied);
        }
        if done {
            (after, wrapped) = (uuid::Uuid::nil(), true);
        }
    }
}

/// How many tenants the worker looks up at once.
const TENANTS_PER_PAGE: i64 = 100;

/// The next tenants after `after` that have pending rows, in the order of their IDs: from one to
/// the next in the index `authz_outbox_due_idx`, so the number of their rows does not count.
async fn pending_tenants(pool: &PgPool, after: uuid::Uuid) -> Result<Vec<uuid::Uuid>> {
    let mut tx = pool.begin().await?;
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await?;
    let page = sqlx::query_scalar(
        "with recursive t(id) as ( \
             (select tenant_id from authz_outbox where applied_at is null and tenant_id > $1 \
              order by tenant_id limit 1) \
             union all \
             select (select o.tenant_id from authz_outbox o where o.applied_at is null \
                     and o.tenant_id > t.id order by o.tenant_id limit 1) \
             from t where t.id is not null) \
         select id from t where id is not null limit $2",
    )
    .bind(after)
    .bind(TENANTS_PER_PAGE)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(page)
}

/// The turn of one tenant in a round of the worker. Returns how many rows were applied.
async fn tenant_turn(
    pool: &PgPool,
    authz: &dyn Authz,
    tenant: TenantId,
    limit: i64,
    time: Duration,
) -> usize {
    // The row for a failure that is not of one row.
    let mut last = 0;
    let res = async {
        let mut tx = pool.begin().await?;
        // One view of the outbox for the whole pass: rows that are committed after the bound was
        // read do not come into it.
        sqlx::query("set transaction isolation level repeatable read")
            .execute(&mut *tx)
            .await?;
        set_tenant(&mut tx, tenant).await?;
        // No statement for one tenant takes longer, however many rows it has: then its pass
        // fails, and the next tenant goes.
        sqlx::query("select set_config('statement_timeout', $1, true)")
            .bind(format!("{}ms", PASS_TIME.as_millis()))
            .execute(&mut *tx)
            .await?;
        // The newest of the oldest `limit` due rows that were tried before, and of those that
        // were not: rows that were tried can wait for one that was not, so they must never
        // keep it out of the pass. When there are more new rows than the limit, the pass ends at
        // the last new one: it reads all rows up to its end, and no row goes before an older new
        // one.
        let due = "select id from authz_outbox where tenant_id = $1 and applied_at is null \
             and (retry_at is null or retry_at <= now()) and";
        let newest: Option<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "select case when n.rows = $2 then n.last else greatest(n.last, t.last) end from \
             (select count(*) as rows, max(id) as last from \
              ({due} not {TRIED} order by id limit $2) p) n, \
             (select max(id) as last from \
              ({due} {TRIED} order by id limit $2) p) t",
        )))
        .bind(tenant.0)
        .bind(limit)
        .fetch_one(&mut *tx)
        .await?;
        let Some(newest) = newest else {
            return Ok(None);
        };
        last = newest;
        let done = apply_rows(&mut tx, authz, tenant, last, time, Locked::Leave).await?;
        tx.commit().await?;
        Ok::<_, ApplyFailure>(Some(done))
    }
    .await;
    match res {
        Ok(None) => return 0,
        Ok(Some(done)) => {
            log_refused(tenant, &done);
            return done.rows;
        }
        Err(f) if is_late(&f.error) => tracing::error!(
            %tenant, "the authz outbox rows of a tenant take too long; its pass was skipped"
        ),
        // Another server or a request works on this tenant.
        Err(f) if is_locked(&f.error) || is_changed(&f.error) => {}
        Err(f) => note_failure(pool, tenant, last, &f).await,
    }
    0
}

/// The background worker: applies pending rows every `every`, forever, and logs an error every
/// [`STATS_EVERY`] while permission changes wait too long. Spawn it once per server.
pub async fn run_worker(pool: PgPool, authz: std::sync::Arc<dyn Authz>, every: Duration) {
    let mut tick = tokio::time::interval(every);
    let mut stats_at = tokio::time::Instant::now() + STATS_EVERY;
    loop {
        tick.tick().await;
        loop {
            match apply_pending(&pool, authz.as_ref(), ROWS_PER_TENANT).await {
                // A tenant can have more rows than its bound.
                Ok(n) if n >= ROWS_PER_TENANT as usize => continue,
                Ok(_) => break,
                Err(e) => {
                    tracing::warn!(error = %e, "authz outbox worker failed");
                    break;
                }
            }
        }
        if tokio::time::Instant::now() >= stats_at {
            stats_at = tokio::time::Instant::now() + STATS_EVERY;
            match pending_stats(&pool).await {
                Ok(s) if s.oldest_age_seconds > PENDING_ALERT_SECONDS => tracing::error!(
                    pending = s.count,
                    set_aside = s.set_aside,
                    max_attempts = s.max_attempts,
                    oldest_age_seconds = s.oldest_age_seconds,
                    "permission changes wait in the authz outbox"
                ),
                Ok(_) => {}
                Err(e) if is_late(&e) => {
                    tracing::error!("very many permission changes wait in the authz outbox")
                }
                Err(e) => tracing::warn!(error = %e, "authz outbox stats failed"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::memory::MemoryAuthz;
    use super::super::{ObjectRef, Relationship, SubjectRef};
    use super::*;

    /// Makes a tenant row (no root node: the outbox needs only the tenant).
    pub(crate) async fn tenant(pool: &PgPool) -> TenantId {
        let t = TenantId::new();
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "insert into tenants (id, name, kind, created_kind, created_by) \
             values ($1, 'test', 'personal', 'user', $2)",
        )
        .bind(t.0)
        .bind(uuid::Uuid::now_v7())
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        t
    }

    /// A transaction in one tenant (row-level security).
    async fn ttx(pool: &PgPool, t: TenantId) -> sqlx::Transaction<'static, sqlx::Postgres> {
        let mut tx = pool.begin().await.unwrap();
        set_tenant(&mut tx, t).await.unwrap();
        tx
    }

    fn viewer(node: &str, user: &str) -> RelationshipUpdate {
        RelationshipUpdate::Touch(Relationship {
            object: ObjectRef::new("node", node),
            relation: "viewer".into(),
            subject: SubjectRef::object(ObjectRef::new("user", user)),
        })
    }

    async fn sees(authz: &MemoryAuthz, node: &str, user: &str) -> bool {
        authz
            .check(
                &SubjectRef::object(ObjectRef::new("user", user)),
                "view",
                &ObjectRef::new("node", node),
                None,
            )
            .await
            .unwrap()
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn enqueue_then_apply(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = MemoryAuthz::default();
        let mut tx = ttx(&pool, t).await;
        let id = enqueue(&mut tx, t, &[viewer("n1", "u1")]).await.unwrap();
        tx.commit().await.unwrap();
        assert!(!sees(&authz, "n1", "u1").await);
        assert_eq!(pending_count(&pool).await.unwrap(), 1);
        let mut conn = ttx(&pool, t).await;
        assert_eq!(latest_token(&mut conn, t).await.unwrap(), None);
        drop(conn);

        let token = apply_after_commit(&pool, &authz, t, &[id]).await.unwrap();
        assert!(sees(&authz, "n1", "u1").await);
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
        let mut conn = ttx(&pool, t).await;
        assert_eq!(
            latest_token(&mut conn, t).await.unwrap(),
            Some(token.clone())
        );
        // Applying again returns the stored token and writes nothing.
        let again = apply(&mut conn, &authz, t, id).await.unwrap();
        assert_eq!(again, token);
    }

    /// A release from before TREE-1 sends a stored row as it is (integration of run 45).
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_stored_row_names_each_relationship_once(pool: PgPool) {
        let t = tenant(&pool).await;
        let gone = |u: RelationshipUpdate| RelationshipUpdate::Delete(u.relationship().clone());
        let (a, b) = (viewer("n1", "u1"), viewer("n1", "u2"));
        let mut tx = ttx(&pool, t).await;
        let id = enqueue(
            &mut tx,
            t,
            &[a.clone(), gone(b.clone()), gone(a.clone()), gone(b.clone())],
        )
        .await
        .unwrap();
        let row: serde_json::Value =
            sqlx::query_scalar("select updates from authz_outbox where id = $1")
                .bind(id)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        let stored: Vec<RelationshipUpdate> = serde_json::from_value(row).unwrap();
        assert_eq!(stored, [gone(a), gone(b)]);
    }

    /// The freshness of a request (decision 0002-4): `PgFreshness` reads the tenant's newest
    /// applied token under row-level security, and only that tenant's. A connection that has
    /// not set the tenant sees no row, which is why `latest_token` alone is not enough.
    #[sqlx::test(migrations = "../../migrations")]
    async fn freshness_reads_the_tenant_token_under_rls(pool: PgPool) {
        use super::super::Freshness;
        let (t, other) = (tenant(&pool).await, tenant(&pool).await);
        let authz = MemoryAuthz::default();
        let fresh = PgFreshness::new(pool.clone());
        assert_eq!(fresh.tenant_token(t).await.unwrap(), None);
        let mut tx = ttx(&pool, t).await;
        let id = enqueue(&mut tx, t, &[viewer("n1", "u1")]).await.unwrap();
        tx.commit().await.unwrap();
        // Not applied yet: no token.
        assert_eq!(fresh.tenant_token(t).await.unwrap(), None);
        let token = apply_after_commit(&pool, &authz, t, &[id]).await.unwrap();
        assert_eq!(fresh.tenant_token(t).await.unwrap(), Some(token));
        assert_eq!(fresh.tenant_token(other).await.unwrap(), None);
        // Without `ruum.tenant_id` row-level security hides the row.
        let mut conn = pool.acquire().await.unwrap();
        assert_eq!(latest_token(&mut conn, t).await.unwrap(), None);
        drop(conn);
        // A lookup that fails is an error, never "no token".
        pool.close().await;
        assert!(fresh.tenant_token(t).await.is_err());
    }

    /// The checks see a change of rights only when the outbox applied it. A gateway that asked
    /// between the commit and then got the rights of before, so it hears of the change again. A
    /// new node and a file are no news (card GW-FEED).
    #[sqlx::test(migrations = "../../migrations")]
    async fn an_applied_change_of_rights_tells_the_gateways(pool: PgPool) {
        use crate::apps::store::conformance::tests::{pg_app_node, pg_tenant};
        use crate::gateway_invalidations::postgres::PgGatewayInvalidations;
        use crate::gateway_invalidations::{Found, GatewayInvalidationStore};
        use crate::ids::NodeId;

        async fn news(pool: &PgPool, t: TenantId, updates: &[RelationshipUpdate]) -> Vec<String> {
            let feed = PgGatewayInvalidations::new(pool.clone());
            let before = feed.look(None).await.unwrap().now.seen;
            let mut tx = ttx(pool, t).await;
            let id = enqueue(&mut tx, t, updates).await.unwrap();
            tx.commit().await.unwrap();
            apply_after_commit(pool, &MemoryAuthz::default(), t, &[id])
                .await
                .unwrap();
            match feed.look(Some(&before)).await.unwrap().found {
                Found::Items(items) => items.into_iter().map(|i| i.kind).collect(),
                other => panic!("{other:?}"),
            }
        }

        let (t, u) = pg_tenant(&pool).await;
        let app = pg_app_node(&pool, t, u).await;
        let on_the_app = viewer(&app.to_string(), "u1");
        // The worker cannot tell a workspace without apps from one whose first app is younger than
        // its snapshot, so both get the row.
        assert_eq!(
            news(&pool, t, std::slice::from_ref(&on_the_app)).await,
            ["tenant_access_changed"],
            "no app that the worker sees"
        );
        let mut tx = ttx(&pool, t).await;
        sqlx::query("insert into apps (tenant_id, node_id, slug) values ($1, $2, 'news')")
            .bind(t)
            .bind(app)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            news(&pool, t, &[on_the_app]).await,
            ["tenant_access_changed"]
        );
        let new = Relationship {
            object: ObjectRef::new("node", app.to_string()),
            relation: "parent".into(),
            subject: SubjectRef::object(ObjectRef::new("node", NodeId::new().to_string())),
        };
        assert!(
            news(&pool, t, &[RelationshipUpdate::Touch(new.clone())])
                .await
                .is_empty()
        );
        assert_eq!(
            news(&pool, t, &[RelationshipUpdate::Delete(new)]).await,
            ["tenant_access_changed"],
            "a node that moved away"
        );
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn a_rolled_back_write_leaves_nothing(pool: PgPool) {
        let t = tenant(&pool).await;
        let mut tx = ttx(&pool, t).await;
        enqueue(&mut tx, t, &[viewer("n1", "u1")]).await.unwrap();
        tx.rollback().await.unwrap();
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn the_worker_applies_in_order(pool: PgPool) {
        let t1 = tenant(&pool).await;
        let t2 = tenant(&pool).await;
        let authz = MemoryAuthz::default();
        let mut tx1 = ttx(&pool, t1).await;
        enqueue(&mut tx1, t1, &[viewer("a", "u")]).await.unwrap();
        tx1.commit().await.unwrap();
        let mut tx2 = ttx(&pool, t2).await;
        enqueue(&mut tx2, t2, &[viewer("b", "u")]).await.unwrap();
        tx2.commit().await.unwrap();
        let del = match viewer("a", "u") {
            RelationshipUpdate::Touch(r) => RelationshipUpdate::Delete(r),
            d => d,
        };
        let mut tx1 = ttx(&pool, t1).await;
        enqueue(&mut tx1, t1, &[del]).await.unwrap();
        tx1.commit().await.unwrap();
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 3);
        // Touch then delete, in this order: the tuple is gone.
        assert!(!sees(&authz, "a", "u").await);
        assert!(sees(&authz, "b", "u").await);
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn a_failed_apply_stays_pending(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = MemoryAuthz::default();
        let bad = RelationshipUpdate::Touch(Relationship {
            object: ObjectRef::new("node", "n"),
            relation: "no_such_relation".into(),
            subject: SubjectRef::object(ObjectRef::new("user", "u")),
        });
        let mut tx = ttx(&pool, t).await;
        let id = enqueue(&mut tx, t, &[bad]).await.unwrap();
        tx.commit().await.unwrap();
        assert!(apply_after_commit(&pool, &authz, t, &[id]).await.is_none());
        assert_eq!(pending_count(&pool).await.unwrap(), 1);
        let mut conn = ttx(&pool, t).await;
        let (attempts, err): (i32, Option<String>) = sqlx::query_as(
            "select attempts, last_error from authz_outbox where tenant_id = $1 and id = $2",
        )
        .bind(t.0)
        .bind(id)
        .fetch_one(&mut *conn)
        .await
        .unwrap();
        assert_eq!(attempts, 1);
        assert!(err.unwrap().contains("no_such_relation"));
    }

    /// A failure is on the row that the engine refused, and that row is alone: the later row of
    /// the tenant is applied (card TREE-1; before, it waited behind the refused one for ever).
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_refusal_is_recorded_on_its_row_and_holds_nothing_back(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = MemoryAuthz::default();
        let bad = RelationshipUpdate::Touch(Relationship {
            object: ObjectRef::new("node", "n"),
            relation: "no_such_relation".into(),
            subject: SubjectRef::object(ObjectRef::new("user", "u")),
        });
        let mut tx = ttx(&pool, t).await;
        // The refused row also names a relationship that the engine takes.
        let head = enqueue(&mut tx, t, &[bad.clone(), viewer("n1", "u")])
            .await
            .unwrap();
        let later = enqueue(&mut tx, t, &[viewer("n2", "u")]).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(pending_stats(&pool).await.unwrap().count, 2);
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        assert!(sees(&authz, "n1", "u").await);
        assert!(sees(&authz, "n2", "u").await);
        assert!(
            apply_after_commit(&pool, &authz, t, &[later])
                .await
                .is_some()
        );
        // The refused row waits for its time: no second try in the calls above and below.
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
        let mut conn = ttx(&pool, t).await;
        let (attempts, err, updates, parked): (i32, Option<String>, serde_json::Value, bool) =
            sqlx::query_as(
                "select attempts, last_error, updates, retry_at > now() from authz_outbox \
                 where tenant_id = $1 and id = $2",
            )
            .bind(t.0)
            .bind(head)
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        drop(conn);
        assert_eq!(attempts, 1);
        assert!(err.unwrap().contains("no_such_relation"));
        assert_eq!(updates, serde_json::to_value([bad]).unwrap());
        assert!(parked);
        let stats = pending_stats(&pool).await.unwrap();
        assert_eq!(
            (stats.count, stats.max_attempts, stats.set_aside),
            (1, 1, 1)
        );
        assert!(stats.oldest_age_seconds >= 0.0);
    }

    fn off(u: RelationshipUpdate) -> RelationshipUpdate {
        match u {
            RelationshipUpdate::Touch(r) | RelationshipUpdate::Delete(r) => {
                RelationshipUpdate::Delete(r)
            }
        }
    }

    fn tenant_rel(relation: &str, user: &str) -> RelationshipUpdate {
        RelationshipUpdate::Touch(Relationship {
            object: ObjectRef::new("tenant", "t"),
            relation: relation.into(),
            subject: SubjectRef::object(ObjectRef::new("user", user)),
        })
    }

    /// What [`Picky`] answers to a write that touches a relationship whose text holds a word
    /// (`RefuseAll`: that names it, also in a delete).
    #[derive(Clone, Copy, PartialEq)]
    enum Answer {
        Refuse,
        RefuseAll,
        Away,
    }

    /// An engine that does not take some touches.
    #[derive(Default)]
    struct Picky {
        inner: MemoryAuthz,
        last: std::sync::Mutex<Option<ConsistencyToken>>,
        /// For each check of `editors_cannot_share`: the token asked for, and the last write.
        fresh: std::sync::Mutex<Vec<[Option<ConsistencyToken>; 2]>>,
        not: std::sync::Mutex<Option<(String, Answer)>>,
    }

    impl Picky {
        fn new(word: &str, answer: Answer) -> Self {
            Self {
                not: std::sync::Mutex::new(Some((word.into(), answer))),
                ..Self::default()
            }
        }

        fn heal(&self) {
            *self.not.lock().unwrap() = None;
        }
    }

    #[async_trait::async_trait]
    impl Authz for Picky {
        async fn find(
            &self,
            object_type: &str,
            object_id: Option<&str>,
            relation: &str,
            subject: &SubjectRef,
            limit: u32,
        ) -> Result<Vec<Relationship>> {
            self.inner
                .find(object_type, object_id, relation, subject, limit)
                .await
        }
        async fn check(
            &self,
            subject: &SubjectRef,
            permission: &str,
            object: &ObjectRef,
            at_least: Option<&ConsistencyToken>,
        ) -> Result<bool> {
            if permission == "editors_cannot_share" {
                let last = self.last.lock().unwrap().clone();
                self.fresh.lock().unwrap().push([at_least.cloned(), last]);
            }
            self.inner
                .check(subject, permission, object, at_least)
                .await
        }
        async fn check_bulk(
            &self,
            subject: &SubjectRef,
            permission: &str,
            objects: &[ObjectRef],
        ) -> Result<Vec<bool>> {
            self.inner.check_bulk(subject, permission, objects).await
        }
        async fn write(&self, updates: Vec<RelationshipUpdate>) -> Result<ConsistencyToken> {
            let not = self.not.lock().unwrap().clone();
            if let Some((word, answer)) = not
                && updates.iter().any(|u| {
                    (answer == Answer::RefuseAll || matches!(u, RelationshipUpdate::Touch(_)))
                        && u.relationship().to_string().contains(&word)
                })
            {
                return Err(match answer {
                    Answer::Away => Error::Internal("the engine is away".into()),
                    _ => Error::EngineRefused(format!("no {word}")),
                });
            }
            let token = self.inner.write(updates).await?;
            *self.last.lock().unwrap() = Some(token.clone());
            Ok(token)
        }
        async fn read(&self, object: &ObjectRef) -> Result<Vec<Relationship>> {
            self.inner.read(object).await
        }
    }

    async fn put(pool: &PgPool, t: TenantId, updates: &[RelationshipUpdate]) -> i64 {
        let mut tx = ttx(pool, t).await;
        let id = enqueue(&mut tx, t, updates).await.unwrap();
        tx.commit().await.unwrap();
        id
    }

    /// Makes every row due now, as the time does.
    async fn all_due(pool: &PgPool, t: TenantId) {
        let mut tx = ttx(pool, t).await;
        sqlx::query("update authz_outbox set retry_at = null where tenant_id = $1")
            .bind(t.0)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    /// A revocation behind a refused row takes effect, and the late try of the refused row does
    /// not bring back what a later row took away.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_late_try_never_brings_back_a_revoked_right(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new("node:late", Answer::Refuse);
        put(&pool, t, &[viewer("n1", "u")]).await;
        put(&pool, t, &[viewer("late", "u"), viewer("late", "v")]).await;
        let revoked = put(
            &pool,
            t,
            &[off(viewer("n1", "u")), off(viewer("late", "u"))],
        )
        .await;
        assert!(
            apply_after_commit(&pool, &authz, t, &[revoked])
                .await
                .is_some()
        );
        assert!(!sees(&authz.inner, "n1", "u").await);
        assert_eq!(pending_count(&pool).await.unwrap(), 1);
        // The engine takes the row now: the right that nobody revoked comes, the other does not.
        authz.heal();
        all_due(&pool, t).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        assert!(sees(&authz.inner, "late", "v").await);
        assert!(!sees(&authz.inner, "late", "u").await);
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
    }

    /// A refused row whose every update a later row replaced has nothing left to do: it ends.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_refused_row_ends_when_later_rows_replaced_it(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new("node:late", Answer::Refuse);
        put(&pool, t, &[viewer("late", "u")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
        put(&pool, t, &[off(viewer("late", "u"))]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 2);
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
    }

    /// The refused update takes rights away ("can view" instead of "manages everything"): the
    /// membership of its own row and the grants of later rows wait, revocations do not.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_refused_narrowing_touch_holds_grants_but_no_revocation(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new("content_viewer", Answer::Refuse);
        put(&pool, t, &[viewer("n1", "u")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        put(
            &pool,
            t,
            &[tenant_rel("member", "m"), tenant_rel("content_viewer", "m")],
        )
        .await;
        put(&pool, t, &[viewer("n2", "u"), off(viewer("n1", "u"))]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
        let members = || async {
            let mut v: Vec<String> = authz
                .inner
                .read(&ObjectRef::new("tenant", "t"))
                .await
                .unwrap()
                .into_iter()
                .map(|r| r.relation)
                .collect();
            v.sort();
            v
        };
        assert!(members().await.is_empty(), "no member without the limit");
        assert!(!sees(&authz.inner, "n1", "u").await, "revoked at once");
        assert!(!sees(&authz.inner, "n2", "u").await, "the grant waits");
        // The rule also holds in a later pass, while the refused row is not due.
        put(&pool, t, &[viewer("n3", "u")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
        assert!(!sees(&authz.inner, "n3", "u").await);
        authz.heal();
        all_due(&pool, t).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 3);
        assert_eq!(members().await, ["content_viewer", "member"]);
        assert!(sees(&authz.inner, "n2", "u").await);
        assert!(sees(&authz.inner, "n3", "u").await);
        assert!(!sees(&authz.inner, "n1", "u").await);
    }

    fn parent(node: &str, of: &str) -> RelationshipUpdate {
        RelationshipUpdate::Touch(Relationship {
            object: ObjectRef::new("node", node),
            relation: "parent".into(),
            subject: SubjectRef::object(ObjectRef::new("node", of)),
        })
    }

    fn share_off(node: &str) -> RelationshipUpdate {
        RelationshipUpdate::Touch(Relationship {
            object: ObjectRef::new("node", node),
            relation: SHARE_OFF.into(),
            subject: SubjectRef::object(ObjectRef::new("user", "*")),
        })
    }

    async fn has(authz: &Picky, on: &str, permission: &str, user: &str) -> bool {
        let (kind, id) = on.split_once(':').unwrap();
        authz
            .inner
            .check(
                &SubjectRef::object(ObjectRef::new("user", user)),
                permission,
                &ObjectRef::new(kind, id),
                None,
            )
            .await
            .unwrap()
    }

    async fn retry_in(pool: &PgPool, t: TenantId, id: i64, seconds: Option<f64>) {
        let mut tx = ttx(pool, t).await;
        sqlx::query(
            "update authz_outbox set retry_at = now() + make_interval(secs => $3) \
             where tenant_id = $1 and id = $2",
        )
        .bind(t.0)
        .bind(id)
        .bind(seconds)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    /// The end of a hold makes every row that waited due, also one that is later than the row
    /// that the request asked for.
    #[sqlx::test(migrations = "../../migrations")]
    async fn the_end_of_a_hold_makes_the_waiting_rows_due(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new("content_viewer", Answer::Refuse);
        let hold = put(&pool, t, &[tenant_rel("content_viewer", "q")]).await;
        put(&pool, t, &[viewer("n1", "u")]).await;
        put(&pool, t, &[viewer("n2", "u")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
        authz.heal();
        // The limit is not needed any more: a new row ends the hold.
        let end = put(&pool, t, &[off(tenant_rel("content_viewer", "q"))]).await;
        assert!(end > hold);
        assert!(apply_after_commit(&pool, &authz, t, &[end]).await.is_some());
        assert!(sees(&authz.inner, "n1", "u").await && sees(&authz.inner, "n2", "u").await);
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
        // The same when the engine takes the limit at last, for a row after the asked one.
        *authz.not.lock().unwrap() = Some(("content_viewer".into(), Answer::Refuse));
        let hold = put(&pool, t, &[tenant_rel("content_viewer", "q")]).await;
        put(&pool, t, &[viewer("n3", "u")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
        authz.heal();
        retry_in(&pool, t, hold, None).await;
        apply_after_commit(&pool, &authz, t, &[hold]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        assert!(sees(&authz.inner, "n3", "u").await);
    }

    /// The engine never gets a move into a shared folder that a later row took back, not even for
    /// the time between two requests: also when the later row is not tried yet, and when it is
    /// later than the row that the request asked for (Kimi's TREE1-RC-1).
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_superseded_update_is_never_sent(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::default();
        put(&pool, t, &[parent("n", "p0"), viewer("shared", "u")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        *authz.not.lock().unwrap() = Some(("node:n#parent".into(), Answer::Refuse));
        let into = put(&pool, t, &[off(parent("n", "p0")), parent("n", "shared")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
        let out = put(&pool, t, &[off(parent("n", "shared")), parent("n", "p2")]).await;
        authz.heal();
        retry_in(&pool, t, into, None).await;
        apply_after_commit(&pool, &authz, t, &[into]).await;
        assert!(!sees(&authz.inner, "n", "u").await, "the older row alone");
        // The engine goes away at the later row: nothing of the older one is there either.
        *authz.not.lock().unwrap() = Some(("p2".into(), Answer::Away));
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
        assert!(!sees(&authz.inner, "n", "u").await);
        authz.heal();
        apply_after_commit(&pool, &authz, t, &[out]).await;
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
        let places = authz
            .inner
            .read(&ObjectRef::new("node", "n"))
            .await
            .unwrap();
        assert_eq!(places.len(), 1);
        assert_eq!(places[0].subject.object.object_id, "p2");
    }

    /// The same with more rows between the two than one round of the worker takes.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_superseded_update_is_never_sent_behind_many_rows(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::default();
        put(&pool, t, &[parent("n", "p0"), viewer("shared", "u")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        *authz.not.lock().unwrap() = Some(("node:n#parent".into(), Answer::Refuse));
        let into = put(&pool, t, &[off(parent("n", "p0")), parent("n", "shared")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
        let mut tx = ttx(&pool, t).await;
        for i in 0..ROWS_PER_TENANT + 2 {
            enqueue(&mut tx, t, &[viewer(&format!("m{i}"), "v")])
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
        put(&pool, t, &[off(parent("n", "shared")), parent("n", "p2")]).await;
        authz.heal();
        retry_in(&pool, t, into, None).await;
        apply_after_commit(&pool, &authz, t, &[into]).await;
        assert!(!sees(&authz.inner, "n", "u").await);
    }

    /// Two moves that the engine refused themselves, without a hold: the older one never takes
    /// effect without the later one, whatever their times are. Between them a grant on the shared
    /// folder, so the first move alone would show the node.
    #[sqlx::test(migrations = "../../migrations")]
    async fn refused_moves_go_in_their_order(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::default();
        put(&pool, t, &[parent("n", "p0"), viewer("shared", "u")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        *authz.not.lock().unwrap() = Some(("node:n#parent".into(), Answer::Refuse));
        put(&pool, t, &[off(parent("n", "p0")), parent("n", "shared")]).await;
        apply_pending(&pool, &authz, 100).await.unwrap();
        let last = put(&pool, t, &[off(parent("n", "shared")), parent("n", "p2")]).await;
        apply_pending(&pool, &authz, 100).await.unwrap();
        authz.heal();
        all_due(&pool, t).await;
        retry_in(&pool, t, last, Some(600.0)).await;
        apply_pending(&pool, &authz, 100).await.unwrap();
        assert!(
            !sees(&authz.inner, "n", "u").await,
            "moved out, but visible"
        );
        all_due(&pool, t).await;
        apply_pending(&pool, &authz, 100).await.unwrap();
        let places = authz
            .inner
            .read(&ObjectRef::new("node", "n"))
            .await
            .unwrap();
        assert_eq!(places.len(), 1, "the old place is gone too: {places:?}");
        assert_eq!(places[0].subject.object.object_id, "p2");
    }

    /// A row that waited and is applied takes the later rows with it in the same pass, whatever
    /// their own times are.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_late_row_takes_the_later_rows_with_it(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new("node:", Answer::Refuse);
        let first = put(&pool, t, &[viewer("n1", "u")]).await;
        put(&pool, t, &[viewer("n2", "u")]).await;
        put(&pool, t, &[viewer("n3", "u")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
        authz.heal();
        // Only the first one is due. The worker's bound is the last due row, so a new row makes
        // the pass reach all.
        retry_in(&pool, t, first, None).await;
        put(&pool, t, &[viewer("other", "u")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 4);
    }

    /// While the engine refuses a move, nobody gets anything by the old place of the node: not by
    /// a grant on that place, not by a share setting of the node (Kimi's TREE1-MOVE-SHARE-1), and
    /// not by what comes below the node. Revocations go.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_refused_move_gives_nothing_at_the_old_place(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::default();
        let editor = RelationshipUpdate::Touch("node:n#editor@user:e".parse().unwrap());
        let start = [
            parent("n", "old"),
            viewer("old", "u"),
            viewer("old", "x"),
            editor,
            share_off("n"),
            share_off("new"),
            parent("m", "q"),
        ];
        put(&pool, t, &start).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        *authz.not.lock().unwrap() = Some(("node:n#parent".into(), Answer::Refuse));
        put(&pool, t, &[off(parent("n", "old")), parent("n", "new")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
        put(&pool, t, &[viewer("old", "v")]).await;
        put(&pool, t, &[off(share_off("n"))]).await;
        put(&pool, t, &[parent("child", "n")]).await;
        put(&pool, t, &[off(parent("m", "q")), parent("m", "n")]).await;
        put(&pool, t, &[off(viewer("old", "x"))]).await;
        for _ in 0..2 {
            all_due(&pool, t).await;
            apply_pending(&pool, &authz, 100).await.unwrap();
        }
        assert!(
            !sees(&authz.inner, "n", "v").await,
            "a grant on the old place"
        );
        assert!(
            !has(&authz, "node:n", "share", "e").await,
            "the share setting"
        );
        assert!(!sees(&authz.inner, "child", "u").await, "a new item");
        assert!(!sees(&authz.inner, "m", "u").await, "another move");
        assert!(!sees(&authz.inner, "n", "x").await, "a revocation goes");
        authz.heal();
        for _ in 0..3 {
            all_due(&pool, t).await;
            apply_pending(&pool, &authz, 100).await.unwrap();
        }
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
        assert!(!sees(&authz.inner, "m", "u").await);
        assert!(
            !has(&authz, "node:n", "share", "e").await,
            "`new` has the setting"
        );
        assert!(has(&authz, "node:child", "edit", "e").await);
        assert!(has(&authz, "node:m", "edit", "e").await);
    }

    /// While the engine refuses a move, a purge of the old place does not take the setting away
    /// that keeps the editors of the node from sharing (Kimi's re-check 10).
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_purge_of_an_old_place_gives_no_share(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::default();
        let editor = RelationshipUpdate::Touch("node:n#editor@user:e".parse().unwrap());
        let start = [
            share_off("root"),
            share_off("new"),
            parent("o", "r"),
            parent("n", "o"),
            viewer("o", "u"),
            editor,
            parent("r", "root"),
        ];
        put(&pool, t, &start).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        *authz.not.lock().unwrap() = Some(("node:n#parent".into(), Answer::Refuse));
        put(&pool, t, &[off(parent("n", "o")), parent("n", "new")]).await;
        put(&pool, t, &[off(parent("o", "r")), off(viewer("o", "u"))]).await;
        // Then what was above the old place. Postgres does not know any more that `n` is below it.
        put(&pool, t, &[off(parent("r", "root"))]).await;
        for _ in 0..2 {
            all_due(&pool, t).await;
            apply_pending(&pool, &authz, 100).await.unwrap();
        }
        assert!(!has(&authz, "node:n", "share", "e").await);
        assert!(!sees(&authz.inner, "n", "u").await, "the grants go");
        authz.heal();
        for _ in 0..3 {
            all_due(&pool, t).await;
            apply_pending(&pool, &authz, 100).await.unwrap();
        }
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
        assert!(!has(&authz, "node:n", "share", "e").await);
        assert!(has(&authz, "node:n", "edit", "e").await);
    }

    /// Kimi's TREE1-DETACH-SHARE-1: a folder left its old place and waits for an inner move. A later
    /// row ends its own share setting. That waits until the folder is at its new place.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_node_without_a_place_keeps_its_share_setting(pool: PgPool) {
        // With turns of one request, and with turns that come to the later row in the same pass.
        for time in [Duration::ZERO, PASS_TIME] {
            let t = tenant(&pool).await;
            let authz = Picky::default();
            let editor = RelationshipUpdate::Touch("node:f#editor@user:e".parse().unwrap());
            let start = [
                parent("f", "p"),
                parent("x", "f"),
                share_off("f"),
                share_off("q"),
                editor,
            ];
            put(&pool, t, &start).await;
            assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
            *authz.not.lock().unwrap() = Some(("#parent".into(), Answer::RefuseAll));
            put(&pool, t, &[off(parent("f", "p")), parent("f", "q")]).await;
            put(&pool, t, &[off(parent("x", "f")), parent("x", "r")]).await;
            assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
            put(&pool, t, &[off(share_off("f"))]).await;
            authz.heal();
            for _ in 0..12 {
                all_due(&pool, t).await;
                apply_pending_within(&pool, &authz, 100, time)
                    .await
                    .unwrap();
                assert!(!has(&authz, "node:f", "share", "e").await);
            }
            assert_eq!(pending_count(&pool).await.unwrap(), 0);
            let all = authz
                .inner
                .read(&ObjectRef::new("node", "f"))
                .await
                .unwrap();
            let all: Vec<_> = all.iter().map(|r| r.to_string()).collect();
            assert_eq!(all, ["node:f#editor@user:e", "node:f#parent@node:q"]);
        }
    }

    /// Kimi's re-check 12 of TREE1-RELATED-MOVE-1: the later inner move is committed, but its
    /// process stopped before it was tried. The late try of the outer move takes it into account,
    /// also when it is after the rows of the pass; so does the late try of a grant.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_late_try_waits_for_moves_that_were_never_tried(pool: PgPool) {
        for limit in [1, 100] {
            let t = tenant(&pool).await;
            let authz = Picky::default();
            put(
                &pool,
                t,
                &[parent("f", "p"), parent("x", "f"), viewer("q", "u")],
            )
            .await;
            assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
            *authz.not.lock().unwrap() = Some(("node:f#".into(), Answer::Refuse));
            put(&pool, t, &[off(parent("f", "p")), parent("f", "q")]).await;
            put(&pool, t, &[viewer("f", "v")]).await;
            assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
            put(&pool, t, &[off(parent("x", "f")), parent("x", "r")]).await;
            authz.heal();
            for _ in 0..12 {
                all_due(&pool, t).await;
                apply_pending_within(&pool, &authz, limit, Duration::ZERO)
                    .await
                    .unwrap();
                assert!(!sees(&authz.inner, "x", "u").await, "limit {limit}");
                assert!(!sees(&authz.inner, "x", "v").await, "limit {limit}");
            }
            assert_eq!(pending_count(&pool).await.unwrap(), 0, "limit {limit}");
            assert!(sees(&authz.inner, "f", "u").await);
            assert!(sees(&authz.inner, "f", "v").await);
        }
    }

    /// Kimi's TREE1-DELETE-HOLD-1: the engine refuses to end the policy that members can share. A
    /// later step up to "can edit" and the end of a share setting do not give `share` with it. The
    /// step down goes.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_refused_revocation_holds_what_it_would_limit(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::default();
        let one = |r: &str| RelationshipUpdate::Touch(r.parse().unwrap());
        let policy = one("tenant:t#members_can_share@user:*");
        let start = [
            policy.clone(),
            one("node:n#team@tenant:t"),
            one("node:m#team@tenant:t"),
            share_off("m"),
            tenant_rel("member", "v"),
            tenant_rel("content_viewer", "v"),
            tenant_rel("member", "e"),
            tenant_rel("content_editor", "e"),
            tenant_rel("member", "k"),
            tenant_rel("content_editor", "k"),
        ];
        put(&pool, t, &start).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        assert!(has(&authz, "node:n", "share", "e").await);
        *authz.not.lock().unwrap() = Some(("members_can_share".into(), Answer::RefuseAll));
        put(&pool, t, &[off(policy)]).await;
        let up = [
            off(tenant_rel("content_viewer", "v")),
            tenant_rel("member", "v"),
            tenant_rel("content_editor", "v"),
        ];
        put(&pool, t, &up).await;
        put(&pool, t, &[off(share_off("m"))]).await;
        let down = [
            off(tenant_rel("content_editor", "e")),
            tenant_rel("member", "e"),
            tenant_rel("content_viewer", "e"),
        ];
        put(&pool, t, &down).await;
        put(&pool, t, &[parent("new", "n")]).await;
        for round in 0..8 {
            if round == 3 {
                assert!(!has(&authz, "node:n", "share", "e").await, "the step down");
                authz.heal();
            }
            all_due(&pool, t).await;
            apply_pending(&pool, &authz, 100).await.unwrap();
            assert!(!has(&authz, "node:n", "share", "v").await, "round {round}");
            assert!(!has(&authz, "node:m", "share", "v").await, "round {round}");
            assert!(
                !has(&authz, "node:new", "share", "k").await,
                "round {round}"
            );
        }
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
        assert!(has(&authz, "node:n", "edit", "v").await);
    }

    /// Kimi's TREE1-TRIED-UPGRADE-1: the previous release records a refusal without a mark and
    /// without `retry_at`. Its rows count as refused, so a right that a later row revoked never
    /// comes. A row that only met an engine that was away keeps its turn.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_refused_row_of_the_previous_release_brings_nothing_back(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = MemoryAuthz::default();
        let old = put(&pool, t, &[viewer("n", "u")]).await;
        put(&pool, t, &[off(viewer("n", "u"))]).await;
        let mut tx = ttx(&pool, t).await;
        let raw = "update authz_outbox set attempts = 1, last_error = 'spicedb: 400 Bad Request' \
                   where tenant_id = $1 and id = $2";
        sqlx::query(raw)
            .bind(t.0)
            .bind(old)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        for _ in 0..3 {
            apply_pending_within(&pool, &authz, 100, Duration::ZERO)
                .await
                .unwrap();
            assert!(!sees(&authz, "n", "u").await);
        }
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
        let away = Picky::new("node:", Answer::Away);
        put(&pool, t, &[viewer("n", "u")]).await;
        apply_pending(&pool, &away, 100).await.unwrap();
        let mut tx = ttx(&pool, t).await;
        let tried: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "select {TRIED} from authz_outbox where tenant_id = $1 and applied_at is null"
        )))
        .bind(t.0)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert!(!tried);
    }

    /// Kimi's TREE1-PASS-LIMIT-1: a row that was tried is later than more new rows than a pass
    /// takes. The pass keeps its bound, and the later row does not go before them.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_tried_row_does_not_stretch_the_pass(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = MemoryAuthz::default();
        for i in 0..4 {
            put(&pool, t, &[viewer(&format!("n{i}"), "u")]).await;
        }
        let last = put(&pool, t, &[viewer("last", "u")]).await;
        let mut tx = ttx(&pool, t).await;
        sqlx::query(
            "update authz_outbox set attempts = 1, last_error = 'refused: test' \
             where tenant_id = $1 and id = $2",
        )
        .bind(t.0)
        .bind(last)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(apply_pending(&pool, &authz, 2).await.unwrap(), 2);
        assert_eq!(apply_pending(&pool, &authz, 2).await.unwrap(), 2);
        assert!(
            !sees(&authz, "last", "u").await,
            "not before the older rows"
        );
        assert_eq!(apply_pending(&pool, &authz, 2).await.unwrap(), 1);
        assert!(sees(&authz, "last", "u").await);
    }

    /// Kimi's TREE1-WAIT-TURN-1: a pass that met only rows that wait ends too.
    #[test]
    fn a_pass_over_waiting_rows_ends() {
        let ago = |seconds| Turn {
            started: Instant::now() - Duration::from_secs(seconds),
            time: PASS_TIME,
        };
        assert!(ago(6).is_over() && !ago(6).waited_too_long());
        assert!(ago(11).waited_too_long());
    }

    /// Two moves that the engine refused, one node inside the other: they do not wait for each
    /// other after the repair.
    #[sqlx::test(migrations = "../../migrations")]
    async fn two_refused_moves_do_not_wait_for_each_other(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::default();
        put(&pool, t, &[parent("f", "p"), parent("n", "f")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        *authz.not.lock().unwrap() = Some(("#parent".into(), Answer::RefuseAll));
        put(&pool, t, &[off(parent("f", "p")), parent("f", "q")]).await;
        put(&pool, t, &[off(parent("n", "f")), parent("n", "r")]).await;
        put(&pool, t, &[viewer("q", "u")]).await;
        for _ in 0..2 {
            all_due(&pool, t).await;
            assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
        }
        authz.heal();
        // Each turn ends after one request: `n` is never seen in `f` at its new place (Kimi's
        // TREE1-RELATED-MOVE-1).
        for _ in 0..12 {
            all_due(&pool, t).await;
            apply_pending_within(&pool, &authz, 100, Duration::ZERO)
                .await
                .unwrap();
            assert!(!sees(&authz.inner, "n", "u").await);
        }
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
        assert!(sees(&authz.inner, "f", "u").await);
        assert!(!sees(&authz.inner, "n", "u").await);
    }

    /// An operator makes only the refused row due: the rows behind it follow all the same.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_refused_row_made_due_by_hand_ends_the_hold(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new("content_viewer", Answer::Refuse);
        let hold = put(&pool, t, &[tenant_rel("content_viewer", "q")]).await;
        put(&pool, t, &[viewer("n", "u")]).await;
        apply_pending(&pool, &authz, 100).await.unwrap();
        authz.heal();
        retry_in(&pool, t, hold, None).await;
        apply_pending(&pool, &authz, 100).await.unwrap();
        apply_pending(&pool, &authz, 100).await.unwrap();
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
        assert!(sees(&authz.inner, "n", "u").await);
    }

    /// Behind a hold, a step down from "can edit" to "can view" takes effect; the step up to
    /// "manages everything" waits.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_step_down_goes_behind_a_hold(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new("content_viewer@user:q", Answer::Refuse);
        for m in ["m", "k"] {
            put(
                &pool,
                t,
                &[tenant_rel("member", m), tenant_rel("content_editor", m)],
            )
            .await;
        }
        put(&pool, t, &[tenant_rel("content_viewer", "q")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 2);
        put(
            &pool,
            t,
            &[
                off(tenant_rel("content_editor", "m")),
                tenant_rel("member", "m"),
                tenant_rel("content_viewer", "m"),
            ],
        )
        .await;
        put(
            &pool,
            t,
            &[
                off(tenant_rel("content_editor", "k")),
                tenant_rel("member", "k"),
            ],
        )
        .await;
        apply_pending(&pool, &authz, 100).await.unwrap();
        assert!(!has(&authz, "tenant:t", "team_editor", "m").await);
        assert!(has(&authz, "tenant:t", "team_viewer", "m").await);
        assert!(!has(&authz, "tenant:t", "team_manager", "k").await);
        assert!(has(&authz, "tenant:t", "team_editor", "k").await);
    }

    /// Kimi's TREE1-OUTBOX-1: the refused step up to "can edit" is older than the step back to
    /// "can view". Its late try gives nothing.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_late_step_up_never_beats_the_step_down(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new("content_editor", Answer::Refuse);
        put(
            &pool,
            t,
            &[tenant_rel("member", "m"), tenant_rel("content_viewer", "m")],
        )
        .await;
        let up = put(
            &pool,
            t,
            &[
                off(tenant_rel("content_viewer", "m")),
                tenant_rel("member", "m"),
                tenant_rel("content_editor", "m"),
            ],
        )
        .await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        put(
            &pool,
            t,
            &[
                off(tenant_rel("content_editor", "m")),
                tenant_rel("member", "m"),
                tenant_rel("content_viewer", "m"),
            ],
        )
        .await;
        // The newest row owns the role, so it goes, and nothing is left of the older one.
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 2);
        authz.heal();
        assert!(apply_after_commit(&pool, &authz, t, &[up]).await.is_some());
        assert!(!has(&authz, "tenant:t", "team_editor", "m").await);
        assert!(has(&authz, "tenant:t", "team_viewer", "m").await);
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
    }

    /// Kimi's TREE1-OUTBOX-2: a content role that is refused for ever does not hold back a move
    /// out of a shared folder.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_move_out_goes_behind_a_refused_role(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new("content_viewer", Answer::Refuse);
        put(&pool, t, &[parent("n", "shared"), viewer("shared", "u")]).await;
        put(&pool, t, &[tenant_rel("content_viewer", "q")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        assert!(sees(&authz.inner, "n", "u").await);
        let out = put(&pool, t, &[off(parent("n", "shared")), parent("n", "p2")]).await;
        assert!(apply_after_commit(&pool, &authz, t, &[out]).await.is_some());
        assert!(!sees(&authz.inner, "n", "u").await);
    }

    /// Behind a refused `editors_share_off` a move goes too, but it gives nobody `share`: neither
    /// by the setting that it leaves nor by the one that is missing at the new place. The guard
    /// goes when the hold ends.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_move_behind_a_refused_share_setting_gives_no_share(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new("node:p2#editors_share_off", Answer::Refuse);
        let editor = RelationshipUpdate::Touch("node:n#editor@user:e".parse().unwrap());
        put(
            &pool,
            t,
            &[
                share_off("old"),
                viewer("old", "u"),
                parent("n", "old"),
                editor,
            ],
        )
        .await;
        put(&pool, t, &[share_off("p2")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        assert!(!has(&authz, "node:n", "share", "e").await);
        put(&pool, t, &[off(parent("n", "old")), parent("n", "p2")]).await;
        apply_pending(&pool, &authz, 100).await.unwrap();
        assert!(!sees(&authz.inner, "n", "u").await, "moved out at once");
        assert!(has(&authz, "node:n", "edit", "e").await);
        assert!(!has(&authz, "node:n", "share", "e").await, "no new share");
        // Another move takes the end of the guard over; a third one leaves `p2` for good.
        put(&pool, t, &[off(parent("n", "p2")), parent("n", "p3")]).await;
        apply_pending(&pool, &authz, 100).await.unwrap();
        assert!(!has(&authz, "node:n", "share", "e").await);
        authz.heal();
        all_due(&pool, t).await;
        for _ in 0..3 {
            apply_pending(&pool, &authz, 100).await.unwrap();
        }
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
        let left = authz
            .inner
            .read(&ObjectRef::new("node", "n"))
            .await
            .unwrap();
        assert!(left.iter().all(|r| r.relation != SHARE_OFF), "{left:?}");
        assert!(has(&authz, "node:n", "share", "e").await, "p3 allows it");
    }

    /// Kimi's TREE1-MOVE-1: before a move only leaves the old place, the engine is asked if a
    /// setting works there, as fresh as the last write of the same pass. That write can be of a
    /// row that still waits, so its token is not in Postgres.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_move_asks_for_the_setting_after_the_last_write(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new(SHARE_OFF, Answer::Refuse);
        authz
            .inner
            .write(vec![share_off("r"), viewer("r", "x")])
            .await
            .unwrap();
        put(
            &pool,
            t,
            &[
                parent("n", "o"),
                parent("o", "q"),
                RelationshipUpdate::Touch("node:n#editor@user:e".parse().unwrap()),
            ],
        )
        .await;
        put(&pool, t, &[share_off("p")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        // The first move is written in part (the grant waits), the second one loses its guard.
        put(&pool, t, &[viewer("z", "u"), off(viewer("r", "x"))]).await;
        authz
            .inner
            .write(vec![off(parent("o", "q")), parent("o", "r")])
            .await
            .unwrap();
        put(&pool, t, &[off(parent("n", "o")), parent("n", "p")]).await;
        apply_pending(&pool, &authz, 100).await.unwrap();
        let fresh = authz.fresh.lock().unwrap().clone();
        assert_eq!(fresh.len(), 1);
        assert!(fresh[0][1].is_some());
        assert_eq!(fresh[0][0], fresh[0][1], "as fresh as the last write");
        assert!(!has(&authz, "node:n", "share", "e").await);
    }

    /// Kimi's TREE1-TURN-1: a refusal that comes after the time is a refusal. The row is set
    /// aside with its reason, its own revocation is applied, and the later rows get their turn.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_slow_refusal_is_recorded_and_holds_nothing_back(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new("node:late", Answer::Refuse);
        put(&pool, t, &[viewer("n1", "u"), viewer("n2", "u")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        put(
            &pool,
            t,
            &[
                viewer("late1", "u"),
                viewer("late2", "u"),
                off(viewer("n1", "u")),
            ],
        )
        .await;
        put(&pool, t, &[off(viewer("n2", "u"))]).await;
        // No time at all: every answer comes too late.
        let round = || apply_pending_within(&pool, &authz, 100, Duration::ZERO);
        assert_eq!(round().await.unwrap(), 0);
        assert!(!sees(&authz.inner, "n1", "u").await);
        let stats = pending_stats(&pool).await.unwrap();
        assert_eq!(
            (stats.count, stats.set_aside, stats.max_attempts),
            (2, 1, 1)
        );
        for _ in 0..2 {
            round().await.unwrap();
        }
        assert!(!sees(&authz.inner, "n2", "u").await, "the later row went");
        let stats = pending_stats(&pool).await.unwrap();
        assert_eq!((stats.count, stats.set_aside), (1, 1));
    }

    /// Kimi's TREE1-TURN-2: one delete of a removal is refused for ever, and each refusal takes
    /// all the time. The other deletes of the same stage go all the same, after some tries.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_slow_refusal_never_keeps_the_rest_of_its_stage(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::default();
        put(&pool, t, &[tenant_rel("member", "m")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        *authz.not.lock().unwrap() = Some(("tenant:t#owner".into(), Answer::RefuseAll));
        let removed: Vec<_> = ["owner", "admin", "member", "guest"]
            .iter()
            .map(|r| off(tenant_rel(r, "m")))
            .collect();
        put(&pool, t, &removed).await;
        for _ in 0..6 {
            all_due(&pool, t).await;
            apply_pending_within(&pool, &authz, 100, Duration::ZERO)
                .await
                .unwrap();
        }
        assert!(!has(&authz, "tenant:t", "team_manager", "m").await);
        let mut tx = ttx(&pool, t).await;
        let left: serde_json::Value = sqlx::query_scalar(
            "select updates from authz_outbox where tenant_id = $1 and applied_at is null",
        )
        .bind(t.0)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(left, serde_json::to_value(&removed[..1]).unwrap());
    }

    /// Kimi's TREE1-TURN-3: behind a hold a step down goes also when each answer takes all the
    /// time, so that a turn ends after each request.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_slow_step_down_goes_behind_a_hold(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new(SHARE_OFF, Answer::Refuse);
        let editor = [tenant_rel("member", "m"), tenant_rel("content_editor", "m")];
        put(&pool, t, &editor).await;
        put(&pool, t, &[share_off("x")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        put(
            &pool,
            t,
            &[
                off(tenant_rel("content_editor", "m")),
                tenant_rel("member", "m"),
                tenant_rel("content_viewer", "m"),
            ],
        )
        .await;
        for _ in 0..3 {
            apply_pending_within(&pool, &authz, 100, Duration::ZERO)
                .await
                .unwrap();
        }
        assert!(!has(&authz, "tenant:t", "team_editor", "m").await);
        assert!(has(&authz, "tenant:t", "team_viewer", "m").await);
    }

    /// The engine refuses the end of the old role for a while, behind a hold. The new role goes
    /// alone, and the old one ends as soon as the engine takes it, while the hold is still there.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_step_down_in_two_tries_goes_behind_a_hold(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new(SHARE_OFF, Answer::Refuse);
        let editor = [tenant_rel("member", "m"), tenant_rel("content_editor", "m")];
        put(&pool, t, &editor).await;
        let hold = put(&pool, t, &[share_off("x")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        *authz.not.lock().unwrap() = Some(("#content_editor".into(), Answer::RefuseAll));
        retry_in(&pool, t, hold, Some(600.0)).await;
        let down = [
            off(tenant_rel("content_editor", "m")),
            tenant_rel("member", "m"),
            tenant_rel("content_viewer", "m"),
        ];
        let down = put(&pool, t, &down).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
        let roles = authz
            .inner
            .read(&ObjectRef::new("tenant", "t"))
            .await
            .unwrap();
        assert!(roles.iter().any(|r| r.relation == "content_viewer"));
        // It waits for its next try like every refused row.
        assert_eq!(pending_stats(&pool).await.unwrap().set_aside, 2);
        *authz.not.lock().unwrap() = Some((SHARE_OFF.into(), Answer::Refuse));
        retry_in(&pool, t, down, None).await;
        apply_pending(&pool, &authz, 100).await.unwrap();
        assert!(!has(&authz, "tenant:t", "team_editor", "m").await);
        assert!(has(&authz, "tenant:t", "team_viewer", "m").await);
    }

    /// Kimi's TREE1-HOLD-1: a row after the pass takes over a refused limit. The rows between
    /// still see the limit in the next pass, so nobody manages everything on the way.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_limit_that_moved_to_a_later_row_still_holds(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new("content_viewer", Answer::Refuse);
        let (member, limit) = (tenant_rel("member", "q"), tenant_rel("content_viewer", "q"));
        put(&pool, t, &[member.clone(), limit.clone()]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
        put(&pool, t, &[viewer("n", "u")]).await;
        let up = put(&pool, t, &[off(limit.clone()), member.clone()]).await;
        put(&pool, t, &[member, limit]).await;
        all_due(&pool, t).await;
        // The first pass ends before the step up, the second one before the step down.
        apply_pending(&pool, &authz, 1).await.unwrap();
        apply_after_commit(&pool, &authz, t, &[up]).await;
        assert!(!has(&authz, "tenant:t", "team_manager", "q").await);
        authz.heal();
        for _ in 0..3 {
            all_due(&pool, t).await;
            apply_pending(&pool, &authz, 100).await.unwrap();
            assert!(!has(&authz, "tenant:t", "team_manager", "q").await);
        }
        assert!(has(&authz, "tenant:t", "team_viewer", "q").await);
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
    }

    /// The search for the later rows has a limit. Without its answer no row that was tried
    /// before is sent, and the others are. A lock makes the search long here.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_long_search_for_later_rows_ends(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new("node:late", Answer::Refuse);
        put(&pool, t, &[viewer("late", "u")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
        let fine = put(&pool, t, &[viewer("fine", "u")]).await;
        let owner = put(&pool, t, &[off(viewer("late", "u"))]).await;
        authz.heal();
        all_due(&pool, t).await;
        let mut busy = ttx(&pool, t).await;
        sqlx::query("select id from authz_outbox where tenant_id = $1 and id = $2 for update")
            .bind(t.0)
            .bind(owner)
            .execute(&mut *busy)
            .await
            .unwrap();
        let token = apply_after_commit(&pool, &authz, t, &[fine]).await;
        assert!(token.is_some());
        assert!(sees(&authz.inner, "fine", "u").await);
        assert!(!sees(&authz.inner, "late", "u").await);
        busy.rollback().await.unwrap();
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 2);
        assert!(!sees(&authz.inner, "late", "u").await);
    }

    /// Kimi's TREE1-SETTLE-1: of three moves and three roles the first one waits after a refusal,
    /// and a pass finds only the newest one as the owner. The middle one goes on its own later.
    /// Nothing of the first one is left at the end.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_row_between_leaves_nothing_of_an_older_one(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::default();
        let start = [
            parent("n", "p0"),
            viewer("p1", "u"),
            tenant_rel("guest", "m"),
        ];
        put(&pool, t, &start).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        let member = tenant_rel("member", "m");
        let role = |r: &str| tenant_rel(r, "m");
        let steps = [
            vec![
                off(parent("n", "p0")),
                parent("n", "p1"),
                off(role("guest")),
                member.clone(),
                role("content_editor"),
            ],
            vec![
                off(parent("n", "p1")),
                parent("n", "p2"),
                off(role("content_editor")),
                member.clone(),
                role("content_commenter"),
            ],
            vec![
                off(parent("n", "p2")),
                parent("n", "p3"),
                off(role("content_commenter")),
                member,
                role("content_viewer"),
            ],
        ];
        *authz.not.lock().unwrap() = Some((":".into(), Answer::RefuseAll));
        let first = put(&pool, t, &steps[0]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
        authz.heal();
        for step in &steps[1..] {
            put(&pool, t, step).await;
        }
        retry_in(&pool, t, first, None).await;
        apply_after_commit(&pool, &authz, t, &[first]).await;
        assert!(!sees(&authz.inner, "n", "u").await);
        // The middle row alone first, then all.
        for limit in [1, 100, 100, 100] {
            all_due(&pool, t).await;
            apply_pending(&pool, &authz, limit).await.unwrap();
            assert!(!sees(&authz.inner, "n", "u").await);
        }
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
        let of = |kind: &'static str, id: &'static str| {
            let authz = &authz;
            async move {
                let all = authz.inner.read(&ObjectRef::new(kind, id)).await.unwrap();
                all.iter().map(|r| r.to_string()).collect::<Vec<_>>()
            }
        };
        assert_eq!(of("node", "n").await, ["node:n#parent@node:p3"]);
        assert_eq!(
            of("tenant", "t").await,
            ["tenant:t#content_viewer@user:m", "tenant:t#member@user:m"]
        );
    }

    /// Kimi's re-check 8 of TREE1-SETTLE-1: after a move that waits and one that was never tried
    /// comes a change of the share setting only. It does not own the place of the node.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_share_setting_never_owns_a_move(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::default();
        put(
            &pool,
            t,
            &[parent("n", "p0"), viewer("p1", "u"), share_off("n")],
        )
        .await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        *authz.not.lock().unwrap() = Some(("#parent".into(), Answer::Refuse));
        put(&pool, t, &[off(parent("n", "p0")), parent("n", "p1")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
        put(&pool, t, &[off(parent("n", "p1")), parent("n", "p2")]).await;
        let on = RelationshipUpdate::Touch("node:n#editors_share_on@user:*".parse().unwrap());
        put(&pool, t, &[off(share_off("n")), on]).await;
        authz.heal();
        for _ in 0..3 {
            all_due(&pool, t).await;
            apply_pending(&pool, &authz, 1).await.unwrap();
            assert!(!sees(&authz.inner, "n", "u").await);
        }
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
        let all = authz
            .inner
            .read(&ObjectRef::new("node", "n"))
            .await
            .unwrap();
        let all: Vec<_> = all.iter().map(|r| r.to_string()).collect();
        let want = ["node:n#editors_share_on@user:*", "node:n#parent@node:p2"];
        assert_eq!(all, want);
    }

    /// Kimi's TREE1-RELIABILITY-2: many pending rows of one tenant, and one that was tried before,
    /// do not keep the revocation of another tenant.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_large_backlog_delays_only_its_tenant(pool: PgPool) {
        let (large, other) = (tenant(&pool).await, tenant(&pool).await);
        let authz = Picky::new("node:late", Answer::Refuse);
        put(&pool, other, &[viewer("n", "u")]).await;
        put(&pool, large, &[viewer("late", "u")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        let same = serde_json::to_value([viewer("late", "u"), viewer("many", "u")]).unwrap();
        let mut tx = ttx(&pool, large).await;
        sqlx::query(
            "insert into authz_outbox (tenant_id, updates) \
             select $1, $2 from generate_series(1, 10000)",
        )
        .bind(large.0)
        .bind(same)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        put(&pool, other, &[off(viewer("n", "u"))]).await;
        all_due(&pool, large).await;
        let started = Instant::now();
        apply_pending_within(&pool, &authz, 100, Duration::ZERO)
            .await
            .unwrap();
        let took = started.elapsed();
        assert!(!sees(&authz.inner, "n", "u").await);
        assert!(took < Duration::from_secs(20), "{took:?}");
    }

    /// Kimi's TREE1-PARENT-1: one node moved more often than the engine takes updates in one
    /// request, while it refused the moves. After the repair the node is at its last place only.
    #[sqlx::test(migrations = "../../migrations")]
    async fn very_many_refused_moves_of_one_node_end_at_the_last_place(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::default();
        let editor = RelationshipUpdate::Touch("node:n#editor@user:e".parse().unwrap());
        let start = [
            parent("n", "p0"),
            viewer("p0", "u"),
            share_off("p0"),
            editor,
        ];
        put(&pool, t, &start).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        let mut moves: Vec<_> = (0..1100)
            .map(|i| off(parent("n", &format!("p{i}"))))
            .collect();
        moves.push(parent("n", "last"));
        put(&pool, t, &moves).await;
        // A turn without time ends after each request, and the next one goes on (Kimi's
        // TREE1-LONG-MOVE-1). The editors get no `share` before the move is done.
        for left in [603, 105] {
            apply_pending_within(&pool, &authz, 100, Duration::ZERO)
                .await
                .unwrap();
            assert!(!sees(&authz.inner, "n", "u").await);
            assert!(!has(&authz, "node:n", "share", "e").await);
            let mut tx = ttx(&pool, t).await;
            let n: i32 = sqlx::query_scalar(
                "select jsonb_array_length(updates) from authz_outbox \
                 where tenant_id = $1 and applied_at is null",
            )
            .bind(t.0)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            assert_eq!(n, left);
        }
        for _ in 0..3 {
            apply_pending(&pool, &authz, 100).await.unwrap();
        }
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
        let all = authz
            .inner
            .read(&ObjectRef::new("node", "n"))
            .await
            .unwrap();
        let all: Vec<_> = all.iter().map(|r| r.to_string()).collect();
        assert_eq!(all, ["node:n#editor@user:e", "node:n#parent@node:last"]);
        // The same history, and then the node is purged (Kimi's TREE1-PARENT-2).
        put(&pool, t, &[parent("g", "p0")]).await;
        apply_pending(&pool, &authz, 100).await.unwrap();
        assert!(sees(&authz.inner, "g", "u").await);
        let gone: Vec<_> = (0..1100)
            .map(|i| off(parent("g", &format!("p{i}"))))
            .collect();
        put(&pool, t, &gone).await;
        for _ in 0..4 {
            apply_pending_within(&pool, &authz, 100, Duration::ZERO)
                .await
                .unwrap();
        }
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
        let all = authz
            .inner
            .read(&ObjectRef::new("node", "g"))
            .await
            .unwrap();
        assert!(all.is_empty());
    }

    /// The cost of rows that only wait grows with their number, not with its square (that took 400
    /// seconds for 30,000 rows). Now 30,000 rows take 2 seconds in a debug build.
    #[sqlx::test(migrations = "../../migrations")]
    async fn many_waiting_rows_cost_little_each(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new("content_viewer", Answer::Refuse);
        put(&pool, t, &[tenant_rel("content_viewer", "q")]).await;
        put(&pool, t, &[viewer("n", "u")]).await;
        apply_pending(&pool, &authz, 100).await.unwrap();
        let mut tx = ttx(&pool, t).await;
        sqlx::query(
            "insert into authz_outbox (tenant_id, updates, attempts, retry_at) \
             select $1, replace(o.updates::text, '\"n\"', '\"n' || g || '\"')::jsonb, 1, \
             now() + interval '10 min' \
             from generate_series(1, 10000) g, authz_outbox o where o.tenant_id = $1 and o.id = \
             (select max(id) from authz_outbox where tenant_id = $1)",
        )
        .bind(t.0)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        put(&pool, t, &[off(viewer("n", "u"))]).await;
        let started = Instant::now();
        apply_pending(&pool, &authz, 100).await.unwrap();
        let took = started.elapsed();
        eprintln!("10,000 waiting rows: {took:?}");
        assert!(took < Duration::from_secs(20), "{took:?}");
    }

    /// The database and [`key_name`] make the same names.
    #[sqlx::test(migrations = "../../migrations")]
    async fn the_database_names_keys_as_we_do(pool: PgPool) {
        let updates = [
            viewer("n", "u"),
            off(viewer("n", "u")),
            parent("n", "p"),
            share_off("n"),
            tenant_rel("member", "m"),
            off(tenant_rel("content_viewer", "m")),
            tenant_rel("members_can_share", "m"),
        ];
        for u in updates {
            let sql = format!(
                "select {KEY_NAME} from \
                 (select coalesce($1::jsonb -> 'Touch', $1::jsonb -> 'Delete') as r) x"
            );
            let name: String = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(serde_json::to_value(&u).unwrap())
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(name, key_name(&u));
        }
    }

    /// Kimi's TREE1-RELIABILITY-2: a try of an old row reads the newest later row about the same
    /// thing, not the backlog of the tenant. Another transaction has a lock on a row of
    /// the backlog here, so a pass that reads it does nothing.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_late_try_reads_only_the_later_rows_it_needs(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new("node:late", Answer::Refuse);
        let late = [viewer("late", "u"), viewer("late", "v")];
        let first = put(&pool, t, &late).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
        let other = [viewer("other", "u"), viewer("late", "w"), late[0].clone()];
        let other = put(&pool, t, &other).await;
        put(&pool, t, &[late[0].clone(), viewer("more", "u")]).await;
        authz.heal();
        all_due(&pool, t).await;
        let mut busy = ttx(&pool, t).await;
        sqlx::query("select id from authz_outbox where tenant_id = $1 and id = $2 for update")
            .bind(t.0)
            .bind(other)
            .execute(&mut *busy)
            .await
            .unwrap();
        assert!(
            apply_after_commit(&pool, &authz, t, &[first])
                .await
                .is_some()
        );
        assert!(sees(&authz.inner, "late", "v").await);
        assert!(
            !sees(&authz.inner, "late", "u").await,
            "owned by the last row"
        );
        busy.rollback().await.unwrap();
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 2);
        assert!(sees(&authz.inner, "late", "u").await);
        assert!(sees(&authz.inner, "late", "w").await);
    }

    /// An older row that is due gives nothing that a later refused row limits, whatever they are
    /// about: the grant to edit waits for the setting that takes `share` from the editors.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_later_refused_limit_holds_an_older_grant(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new("node:n#", Answer::Refuse);
        let editor = RelationshipUpdate::Touch("node:n#editor@user:e".parse().unwrap());
        let grant = put(&pool, t, &[editor]).await;
        put(&pool, t, &[share_off("n")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
        *authz.not.lock().unwrap() = Some((SHARE_OFF.into(), Answer::Refuse));
        retry_in(&pool, t, grant, None).await;
        apply_after_commit(&pool, &authz, t, &[grant]).await;
        assert!(!has(&authz, "node:n", "share", "e").await);
        authz.heal();
        all_due(&pool, t).await;
        apply_pending(&pool, &authz, 100).await.unwrap();
        apply_pending(&pool, &authz, 100).await.unwrap();
        assert!(has(&authz, "node:n", "edit", "e").await);
        assert!(!has(&authz, "node:n", "share", "e").await);
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
    }

    /// The turn of a tenant ends after its time, also when its rows go well.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_long_turn_ends_for_the_next_tenant(pool: PgPool) {
        let (long, other) = (tenant(&pool).await, tenant(&pool).await);
        let authz = MemoryAuthz::default();
        for i in 0..3 {
            put(&pool, long, &[viewer(&format!("l{i}"), "u")]).await;
        }
        put(&pool, other, &[viewer("fine", "u")]).await;
        let round = || apply_pending_within(&pool, &authz, 100, Duration::ZERO);
        assert_eq!(round().await.unwrap(), 2, "one row of each");
        assert!(sees(&authz, "fine", "u").await);
        assert_eq!(round().await.unwrap(), 1);
        assert_eq!(round().await.unwrap(), 1);
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
        // One long row ends its turn too, between two requests, and stays due.
        let many: Vec<_> = (0..1200).map(|i| viewer(&format!("m{i}"), "u")).collect();
        put(&pool, long, &many).await;
        put(&pool, other, &[viewer("next", "u")]).await;
        assert_eq!(
            round().await.unwrap(),
            1,
            "only the row of the other tenant"
        );
        assert!(sees(&authz, "next", "u").await);
        let part = authz.all().len();
        assert!((500..1000).contains(&part), "{part}");
        let stats = pending_stats(&pool).await.unwrap();
        assert_eq!(
            (stats.count, stats.set_aside, stats.max_attempts),
            (1, 0, 0)
        );
        assert_eq!(round().await.unwrap(), 0);
        assert_eq!(round().await.unwrap(), 1);
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
        assert_eq!(authz.all().len(), 1200 + 5);
    }

    /// The worker does not wait for a tenant that another transaction works on.
    #[sqlx::test(migrations = "../../migrations")]
    async fn the_worker_passes_over_a_busy_tenant(pool: PgPool) {
        let (busy, other) = (tenant(&pool).await, tenant(&pool).await);
        let authz = MemoryAuthz::default();
        put(&pool, busy, &[viewer("busy", "u")]).await;
        put(&pool, other, &[viewer("fine", "u")]).await;
        let mut tx = ttx(&pool, busy).await;
        sqlx::query("select id from authz_outbox where tenant_id = $1 for update")
            .bind(busy.0)
            .execute(&mut *tx)
            .await
            .unwrap();
        let round = tokio::time::timeout(Duration::from_secs(5), async {
            apply_pending(&pool, &authz, 100).await.unwrap()
        });
        assert_eq!(round.await.expect("no wait"), 1);
        assert!(sees(&authz, "fine", "u").await);
        tx.rollback().await.unwrap();
        assert_eq!(pending_stats(&pool).await.unwrap().max_attempts, 0);
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
    }

    /// Kimi's TREE1-COMPAT-1: the previous release reads the token of the newest applied row
    /// without a filter. It must find one, and one that covers what a late row wrote.
    #[sqlx::test(migrations = "../../migrations")]
    async fn the_newest_applied_row_always_has_the_newest_token(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new("node:late", Answer::Refuse);
        put(&pool, t, &[viewer("late", "u")]).await;
        let end = put(&pool, t, &[viewer("n", "u")]).await;
        apply_pending(&pool, &authz, 100).await.unwrap();
        let old = "select zed_token from authz_outbox where tenant_id = $1 \
                   and applied_at is not null order by id desc limit 1";
        let read = || async {
            let mut tx = ttx(&pool, t).await;
            sqlx::query_scalar::<_, Option<String>>(old)
                .bind(t.0)
                .fetch_one(&mut *tx)
                .await
                .unwrap()
        };
        let before = read().await.expect("a token");
        authz.heal();
        all_due(&pool, t).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        let after = read().await.expect("a token");
        assert_ne!(before, after, "the late write counts");
        // A row that wrote nothing.
        let empty = put(&pool, t, &[]).await;
        assert!(empty > end);
        let mut tx = ttx(&pool, t).await;
        mark_applied(&mut tx, t, empty, None).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(read().await, Some(after));
    }

    /// RELIABILITY-4: a tenant whose rows fail and fill the bound does not take the turn of
    /// another tenant.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_stuck_tenant_never_blocks_another(pool: PgPool) {
        let (stuck, other) = (tenant(&pool).await, tenant(&pool).await);
        let authz = Picky::new("node:stuck", Answer::Away);
        for i in 0..4 {
            put(&pool, stuck, &[viewer(&format!("stuck{i}"), "u")]).await;
        }
        put(&pool, other, &[viewer("fine", "u")]).await;
        assert_eq!(apply_pending(&pool, &authz, 3).await.unwrap(), 1);
        assert!(sees(&authz.inner, "fine", "u").await);
        // "Away" keeps the order and the rows as they are.
        assert_eq!(pending_stats(&pool).await.unwrap().set_aside, 0);
        authz.heal();
        assert_eq!(apply_pending(&pool, &authz, 3).await.unwrap(), 3);
        assert_eq!(apply_pending(&pool, &authz, 3).await.unwrap(), 1);
    }

    /// One row with more updates than SpiceDB takes in one write, and with repeats (AUTHZ-1).
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_long_row_with_repeats_is_applied(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = MemoryAuthz::default();
        let mut updates: Vec<_> = (0..1200).map(|i| viewer(&format!("n{i}"), "u")).collect();
        updates.extend(updates.clone());
        let id = put(&pool, t, &updates).await;
        assert!(apply_after_commit(&pool, &authz, t, &[id]).await.is_some());
        assert_eq!(authz.all().len(), 1200);
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
    }

    /// The newest row takes over what older rows still want about the same person, node or
    /// relationship, and nothing else.
    #[test]
    fn a_later_row_takes_over_what_it_names() {
        let row = |id: i64, updates: &[RelationshipUpdate], tried: bool| Pending {
            id,
            updates: updates.to_vec(),
            attempts: 0,
            parked: false,
            tried,
            changed: false,
            end: End::Open,
        };
        let limit = tenant_rel("content_viewer", "m");
        let old = [
            viewer("n1", "u"),
            tenant_rel("member", "m"),
            limit.clone(),
            off(parent("n", "p0")),
            parent("n", "p1"),
        ];
        let mut rows = [
            row(1, &old, true),
            row(
                2,
                &[off(viewer("n3", "u")), tenant_rel("member", "k")],
                false,
            ),
        ];
        settle(&mut rows);
        assert_eq!(rows[0].updates, old);
        assert!(!rows[0].changed && !rows[1].changed && !rows[1].tried);
        // The step up to "can edit" takes the membership too: without the row's limit it would
        // mean "manages everything". The next move also leaves the first place.
        let up = [
            off(limit),
            tenant_rel("member", "m"),
            tenant_rel("content_editor", "m"),
        ];
        let next = [off(parent("n", "p1")), parent("n", "p2")];
        let mut rows = [row(1, &old, true), row(2, &up, false), row(3, &next, false)];
        settle(&mut rows);
        assert_eq!(rows[0].updates, [viewer("n1", "u")]);
        assert_eq!(rows[1].updates, up);
        assert_eq!(rows[2].updates[0], off(parent("n", "p0")));
        assert_eq!(rows[2].updates[1..], next);
        assert!(rows.iter().all(|r| r.changed && r.tried));
        // A row that was never tried keeps its turn.
        let mut rows = [row(1, &old, false), row(2, &up, false)];
        settle(&mut rows);
        assert!(!rows[0].changed);
        rows[0].tried = true;
        settle(&mut rows);
        assert!(rows[0].changed);
    }

    /// The same through the store. Row 1 waits only because row 0 held it back. Row 2 then limits
    /// the same person, and the engine refuses the limit. Row 1 is due before row 2 and must not
    /// give the membership without the limit.
    #[sqlx::test(migrations = "../../migrations")]
    async fn an_older_waiting_row_gives_nothing_that_a_newer_one_limits(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new("content_viewer", Answer::Refuse);
        let zero = put(&pool, t, &[tenant_rel("content_viewer", "q")]).await;
        let one = put(&pool, t, &[tenant_rel("member", "m")]).await;
        put(
            &pool,
            t,
            &[tenant_rel("member", "m"), tenant_rel("content_viewer", "m")],
        )
        .await;
        apply_pending(&pool, &authz, 100).await.unwrap();
        // Row 0 is done, so it holds nothing back, and row 1 is due before row 2.
        let mut tx = ttx(&pool, t).await;
        sqlx::query(
            "update authz_outbox set applied_at = now(), retry_at = null \
             where tenant_id = $1 and id = $2",
        )
        .bind(t.0)
        .bind(zero)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query("update authz_outbox set retry_at = null where tenant_id = $1 and id = $2")
            .bind(t.0)
            .bind(one)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        apply_pending(&pool, &authz, 100).await.unwrap();
        let rels = authz.inner.read(&ObjectRef::new("tenant", "t")).await;
        assert!(rels.unwrap().is_empty(), "no member without the limit");
        // Row 1 ended without a write, so it has no token; it does not hide an older one.
        let mut tx = ttx(&pool, t).await;
        let zed = "update authz_outbox set zed_token = 'old' where tenant_id = $1 and id = $2";
        sqlx::query(zed)
            .bind(t.0)
            .bind(zero)
            .execute(&mut *tx)
            .await
            .unwrap();
        let newest = latest_token(&mut tx, t).await.unwrap();
        assert_eq!(newest, Some(ConsistencyToken("old".into())));
    }

    #[test]
    fn the_wait_after_a_refusal_doubles_to_a_limit() {
        assert_eq!(backoff_seconds(1), 30);
        assert_eq!(backoff_seconds(2), 60);
        assert_eq!(backoff_seconds(5), 480);
        assert_eq!(backoff_seconds(6), LONGEST_RETRY_SECONDS);
        assert_eq!(backoff_seconds(i32::MAX), LONGEST_RETRY_SECONDS);
    }
}
