//! The purge of expired trash (card FILES-SAFE, AUTHZ-5 = FILES-6; design 5.2: "30 days, then
//! purge").
//!
//! **Off by default.** It deletes data of users for good, so a person decides when it starts:
//! `RUUM_TRASH_PURGE` ([`TrashPurge`]) is `off`, `count` (the dry run: the log says what a purge
//! would delete) or `on`. Before `on`:
//! - read the numbers of `count`: items from before the sweeper are all due in the first rounds;
//! - card TREE-1 must run on every server: a purge spares an item that was restored to another
//!   folder meanwhile (FILES-7), and a large permission change is split (AUTHZ-1).
//!
//! A root is due when both are over: its `purge_after`, written when it went to the trash, and the
//! longest trash period of the tenant's plan now (`admin_restore_days`). So a change of the plan
//! never shortens a promise. The store checks both again with the root locked, and reads the plan
//! there: a change of the plan that commits after this check comes after the purge.
//!
//! An item that went to the trash on its own, before the folder around it, has a period of its own,
//! and it can be longer (the space had a larger plan then). The folder waits until the periods of all
//! such items inside it are over: a purge takes everything below the root.
//!
//! Each root is purged in a transaction of its own by [`NodeStore::purge_expired`], as
//! `purgeNode` does it, with the platform's system principal as actor and `reason: expired` in
//! `node.purged`. A root that fails stays, is logged, and does not stop the others. Every replica
//! runs the sweep; a root that another one purged meanwhile is skipped.

use super::NodeStore;
use crate::actor::Context;
use crate::error::{Error, Result};
use crate::ids::TenantId;
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Duration;

/// How often the sweep runs.
pub const SWEEP_EVERY: Duration = Duration::from_secs(3600);
/// The most roots of one tenant that one round purges; the next round goes on. Provisional.
pub const ROOTS_PER_ROUND: usize = 100;

/// The setting `RUUM_TRASH_PURGE`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TrashPurge {
    /// Nothing runs.
    #[default]
    Off,
    /// The sweep counts and logs what is due, and deletes nothing.
    Count,
    /// The sweep purges what is due.
    On,
}

impl TrashPurge {
    /// Reads the setting. Not set or empty is [`TrashPurge::Off`]; an unknown value is an error at
    /// start, so a typing mistake never deletes anything and never hides either.
    pub fn parse(value: Option<&str>) -> Result<Self> {
        match value.map(str::trim) {
            None | Some("") | Some("off") => Ok(Self::Off),
            Some("count") => Ok(Self::Count),
            Some("on") => Ok(Self::On),
            Some(_) => Err(Error::Internal(
                "RUUM_TRASH_PURGE must be `off`, `count` or `on`".into(),
            )),
        }
    }
}

/// What [`NodeStore::purge_expired`] found and did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExpiredTrash {
    /// The trashed roots whose trash period was over at the start.
    pub due: u64,
    /// The nodes that went to the trash with them, and with them only.
    pub nodes: u64,
    /// The sizes of those nodes (the head versions, as the storage usage counts them).
    pub bytes: i64,
    /// The roots that were purged.
    pub purged: u64,
    /// The roots whose purge failed; they stay for the next round.
    pub failed: u64,
}

impl ExpiredTrash {
    fn add(&mut self, other: Self) {
        self.due += other.due;
        self.nodes += other.nodes;
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.purged += other.purged;
        self.failed += other.failed;
    }
}

/// The context of the sweep in one tenant: the platform's system principal, for nobody.
pub(crate) fn context(tenant: TenantId) -> Context {
    Context {
        tenant,
        actor: crate::databases::classes::system_actor(),
        scope: None,
        idempotency_key: None,
    }
}

/// One round over `tenants`. A tenant that fails is logged and does not stop the others.
pub async fn sweep(nodes: &dyn NodeStore, tenants: &[TenantId], mode: TrashPurge) -> ExpiredTrash {
    let mut total = ExpiredTrash::default();
    if mode == TrashPurge::Off {
        return total;
    }
    for tenant in tenants {
        match nodes
            .purge_expired(*tenant, ROOTS_PER_ROUND, mode != TrashPurge::On)
            .await
        {
            Ok(r) => {
                if r != ExpiredTrash::default() {
                    tracing::info!(%tenant, ?mode, ?r, "expired trash");
                }
                total.add(r);
            }
            Err(e) => {
                tracing::warn!(%tenant, error = %e, "the purge of the expired trash failed");
            }
        }
    }
    total
}

/// Runs [`sweep`] for every tenant every `every`, for ever. Returns at once with
/// [`TrashPurge::Off`].
pub async fn run(pool: PgPool, nodes: Arc<dyn NodeStore>, mode: TrashPurge, every: Duration) {
    if mode == TrashPurge::Off {
        return;
    }
    let mut tick = tokio::time::interval(every);
    loop {
        tick.tick().await;
        match tenants(&pool).await {
            Ok(tenants) => {
                let total = sweep(&*nodes, &tenants, mode).await;
                tracing::info!(?mode, ?total, "a round of the expired trash ended");
            }
            Err(e) => tracing::warn!(error = %e, "expired trash: no tenant list"),
        }
    }
}

async fn tenants(pool: &PgPool) -> Result<Vec<TenantId>> {
    let mut tx = pool.begin().await?;
    sqlx::query("select set_config('ruum.system', 'on', true)")
        .execute(&mut *tx)
        .await?;
    let ids: Vec<uuid::Uuid> = sqlx::query_scalar("select id from tenants order by id")
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(ids.into_iter().map(TenantId).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_purge_is_off_unless_a_person_turns_it_on() {
        for off in [None, Some(""), Some("off"), Some(" off ")] {
            assert_eq!(TrashPurge::parse(off).unwrap(), TrashPurge::Off, "{off:?}");
        }
        assert_eq!(TrashPurge::default(), TrashPurge::Off);
        assert_eq!(TrashPurge::parse(Some("count")).unwrap(), TrashPurge::Count);
        assert_eq!(TrashPurge::parse(Some("on")).unwrap(), TrashPurge::On);
        for bad in ["true", "ON", "yes", "1"] {
            assert!(TrashPurge::parse(Some(bad)).is_err(), "{bad}");
        }
    }
}
