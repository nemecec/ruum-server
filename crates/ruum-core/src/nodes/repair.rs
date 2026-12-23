//! The repair of tree and membership relationships that differ from Postgres (card TREE-1).
//!
//! Before card TREE-1, two moves of one node at the same time could leave a second `parent`
//! tuple in the engine (AUTHZ-2, FILES-3), and a role change during a removal could leave a role
//! of a person who is gone (AUTHZ-3). Nothing deletes such a tuple later, and no list shows it.
//! [`run`] compares the engine with the rows, which are the source of truth, and with `apply`
//! writes the difference through the outbox.
//!
//! It is a command of an operator (`ruum-server tree-repair [--apply]`), not a job: it reads the
//! engine once per node. It changes relationships only, never a node, a grant or a membership.
//! It does not look at grants, share links, member links and app bindings.
//!
//! Each fix is decided under the lock that every writer of the same relationships takes (the tree
//! lock, the limit lock) from the row as it is then. So its outbox row comes after every change
//! that it saw, and a change that the engine does not have yet is never undone.

use super::postgres::{is_tombstone, load, lock_tree};
use crate::authz::{
    Authz, ObjectRef, Relationship, RelationshipUpdate, Role, SubjectRef, outbox, tuples,
};
use crate::error::{Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId, UserId};
use crate::journal::postgres::begin_tenant;
use crate::tenants::{MemberRole, hold, relations};
use sqlx::PgPool;
use std::collections::HashSet;
use uuid::Uuid;

/// Nodes per page of the walk.
const PAGE: i64 = 500;

/// One difference between the rows and the engine, with the updates that end it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Difference {
    pub tenant: TenantId,
    /// `node:<id>` or `tenant:<id>`.
    pub object: String,
    pub updates: Vec<RelationshipUpdate>,
}

/// The result of [`run`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub tenants: usize,
    pub nodes: usize,
    pub differences: Vec<Difference>,
}

/// Compares every tenant. Without `apply` it only reports; a change that is on its way to the
/// engine at that moment can then look like a difference.
pub async fn run(pool: &PgPool, authz: &dyn Authz, apply: bool) -> Result<Report> {
    let mut tx = pool.begin().await?;
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await?;
    let tenants: Vec<Uuid> = sqlx::query_scalar("select id from tenants order by id")
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    let mut report = Report::default();
    for tenant in tenants.into_iter().map(TenantId) {
        report.tenants += 1;
        members(pool, authz, tenant, apply, &mut report).await?;
        let mut after = Uuid::nil();
        loop {
            let mut tx = begin_tenant(pool, tenant).await?;
            let page: Vec<(Uuid, Uuid)> = sqlx::query_as(
                "select id, parent_id from nodes where tenant_id = $1 and id > $2 \
                 and parent_id is not null order by id limit $3",
            )
            .bind(tenant.0)
            .bind(after)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await?;
            tx.commit().await?;
            let Some(&(last, _)) = page.last() else { break };
            after = last;
            for (node, parent) in page {
                report.nodes += 1;
                let (node, parent) = (NodeId(node), NodeId(parent));
                let found = parents(authz, node).await?;
                if found != [tuples::node_parent(node, parent)] {
                    self::node(pool, authz, tenant, node, found, apply, &mut report).await?;
                }
            }
        }
    }
    Ok(report)
}

/// The `parent` tuples of a node in the engine.
async fn parents(authz: &dyn Authz, node: NodeId) -> Result<Vec<Relationship>> {
    let mut found = authz.read(&ObjectRef::node(node)).await?;
    found.retain(|r| r.relation == "parent");
    Ok(found)
}

/// A node whose `parent` tuples (`found`) looked wrong: again, under the tree lock.
async fn node(
    pool: &PgPool,
    authz: &dyn Authz,
    tenant: TenantId,
    node: NodeId,
    found: Vec<Relationship>,
    apply: bool,
    report: &mut Report,
) -> Result<()> {
    let mut tx = begin_tenant(pool, tenant).await?;
    lock_tree(&mut tx, tenant).await?;
    let row = match load(&mut tx, tenant, node, true).await {
        Ok(row) => row,
        // Purged meanwhile: its tuples went with it.
        Err(Error::Api(e)) if e.code == ErrorCode::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let purged = is_tombstone(&mut tx, tenant, &row).await?;
    let Some(parent) = row.node.parent_id.map(|p| tuples::node_parent(node, p)) else {
        return Ok(());
    };
    let mut updates: Vec<RelationshipUpdate> = found
        .iter()
        .filter(|r| **r != parent)
        .cloned()
        .map(RelationshipUpdate::Delete)
        .collect();
    // The row for the outbox always names the right place, as a move does (`authz::outbox`,
    // `before_newer`). But the tombstone of a purged typed node has no tuples.
    // What waits in the outbox about other places goes as well: rows that nobody tried yet can be
    // between an old one and this one.
    let waiting =
        outbox::pending_touches(&mut tx, tenant, &HashSet::from([ObjectRef::node(node)])).await?;
    let mut whole: Vec<RelationshipUpdate> = waiting
        .into_iter()
        .filter(|r| r.relation == "parent" && *r != parent)
        .map(RelationshipUpdate::Delete)
        .chain(updates.iter().cloned())
        .collect();
    if purged {
        whole.push(RelationshipUpdate::Delete(parent));
    } else {
        if !found.contains(&parent) {
            updates.push(RelationshipUpdate::Touch(parent.clone()));
        }
        whole.push(RelationshipUpdate::Touch(parent));
    }
    finish(
        tx,
        pool,
        authz,
        tenant,
        ObjectRef::node(node),
        (updates, whole),
        apply,
        report,
    )
    .await
}

/// The roles of the people of a tenant.
async fn members(
    pool: &PgPool,
    authz: &dyn Authz,
    tenant: TenantId,
    apply: bool,
    report: &mut Report,
) -> Result<()> {
    let object = ObjectRef::tenant(tenant);
    let mut tx = begin_tenant(pool, tenant).await?;
    hold::lock_for_count(&mut tx, tenant).await?;
    let rows: Vec<(Uuid, MemberRole, Option<Role>)> =
        sqlx::query_as("select user_id, role, content_role from memberships where tenant_id = $1")
            .bind(tenant.0)
            .fetch_all(&mut *tx)
            .await?;
    let want: HashSet<Relationship> = rows
        .into_iter()
        .flat_map(|(user, role, content)| {
            relations::membership(tenant, UserId(user), None, Some((role, content)))
        })
        .map(|u| u.relationship().clone())
        .collect();
    let have: HashSet<Relationship> = authz
        .read(&object)
        .await?
        .into_iter()
        .filter(|r| {
            relations::MEMBER_RELATIONS.contains(&r.relation.as_str())
                && r.subject.object.object_type == "user"
        })
        .collect();
    let mut updates: Vec<RelationshipUpdate> = have
        .difference(&want)
        .cloned()
        .map(RelationshipUpdate::Delete)
        .collect();
    updates.extend(
        want.difference(&have)
            .cloned()
            .map(RelationshipUpdate::Touch),
    );
    // The row for the outbox states the whole role of each person that it touches, as every row
    // about a role does (`authz::outbox`, `before_newer`). The report has the differences only.
    let people: HashSet<&SubjectRef> = updates.iter().map(|u| &u.relationship().subject).collect();
    let mut whole = Vec::new();
    for person in people {
        for relation in relations::MEMBER_RELATIONS {
            let r = Relationship {
                object: object.clone(),
                relation: relation.into(),
                subject: person.clone(),
            };
            whole.push(if want.contains(&r) {
                RelationshipUpdate::Touch(r)
            } else {
                RelationshipUpdate::Delete(r)
            });
        }
    }
    let updates = (updates, whole);
    finish(tx, pool, authz, tenant, object, updates, apply, report).await
}

/// Records a difference and, with `apply`, writes the second list through the outbox in `tx`.
#[allow(clippy::too_many_arguments)]
async fn finish(
    mut tx: sqlx::Transaction<'static, sqlx::Postgres>,
    pool: &PgPool,
    authz: &dyn Authz,
    tenant: TenantId,
    object: ObjectRef,
    (updates, whole): (Vec<RelationshipUpdate>, Vec<RelationshipUpdate>),
    apply: bool,
    report: &mut Report,
) -> Result<()> {
    if updates.is_empty() {
        return Ok(());
    }
    if apply {
        let id = outbox::enqueue(&mut tx, tenant, &whole).await?;
        tx.commit().await?;
        outbox::apply_after_commit(pool, authz, tenant, &[id]).await;
    }
    report.differences.push(Difference {
        tenant,
        object: object.to_string(),
        updates,
    });
    Ok(())
}
