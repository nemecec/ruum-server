//! The stored usage: what [`UsageStore`] keeps and the types it takes (card I-8).

use super::requests::SlotCounts;
use super::runtime::RunUse;
use super::{Charged, Meter};
use crate::actor::PrincipalKind;
use crate::error::{Error, Result};
use crate::ids::{NodeId, TenantId};
use async_trait::async_trait;
use std::collections::BTreeMap;
use time::{Date, OffsetDateTime};
use uuid::Uuid;

/// How long a store remembers the batches it added ([`UsageStore::prune`]).
pub const BATCH_MEMORY: time::Duration = time::Duration::days(7);
/// A batch is sent at most this long. After it the batch is given up (an undercount): well
/// before the store forgets it, so a late retry never counts twice (Kimi review of I-8,
/// finding 7).
pub const BATCH_LIFE: time::Duration = time::Duration::days(5);
/// How long a store remembers the counting slots of the gateways. The core takes reports of
/// slots of the last two hours only (`rollback::METRICS_RETENTION`).
pub const SLOT_MEMORY: time::Duration = time::Duration::days(2);
/// A slot that waited this long for the store is given up, well before the store forgets it.
pub const SLOT_LIFE: time::Duration = time::Duration::days(1);
/// How long a store remembers a run after its last record.
pub const RUN_MEMORY: time::Duration = time::Duration::days(30);
/// A record of a run that waited this long for the store is given up.
pub const RUN_LIFE: time::Duration = time::Duration::days(5);
/// A storage snapshot that a process claimed and did not finish may be taken over after this.
pub const SNAPSHOT_LEASE: time::Duration = time::Duration::hours(1);

/// Who pays for a counter, as the store keeps it: the app, or the deployer. There is no kind for
/// a visitor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Payer {
    App,
    User {
        id: Uuid,
        on_behalf_of: Option<Uuid>,
    },
    Agent {
        id: Uuid,
        on_behalf_of: Option<Uuid>,
    },
}

impl Payer {
    /// The payer of an event. A deployer that is neither a user nor an agent is refused here
    /// too ([`Charged::Deployer`] can be built without [`Charged::deployer`]), so no other
    /// principal ever reaches a meter.
    pub fn of(charged: Charged) -> Result<Self> {
        match charged {
            Charged::App => Ok(Payer::App),
            Charged::Deployer { actor } => {
                let (id, on_behalf_of) = (actor.actor.id.0, actor.on_behalf_of.map(|u| u.0));
                match actor.actor.kind {
                    _ if id.is_nil() => Err(Error::Internal("a deployer without an ID".into())),
                    PrincipalKind::User => Ok(Payer::User { id, on_behalf_of }),
                    PrincipalKind::Agent => Ok(Payer::Agent { id, on_behalf_of }),
                    other => Err(Error::Internal(format!(
                        "a {other:?} is not a deployer and is never charged"
                    ))),
                }
            }
        }
    }

    /// The columns `charged`, `actor_id` and `on_behalf_of` (nil for "none").
    pub(super) fn columns(self) -> (&'static str, Uuid, Uuid) {
        match self {
            Payer::App => ("app", Uuid::nil(), Uuid::nil()),
            Payer::User { id, on_behalf_of } => ("user", id, on_behalf_of.unwrap_or_default()),
            Payer::Agent { id, on_behalf_of } => ("agent", id, on_behalf_of.unwrap_or_default()),
        }
    }

    pub(super) fn from_columns(charged: &str, id: Uuid, obo: Uuid) -> Option<Self> {
        let on_behalf_of = (!obo.is_nil()).then_some(obo);
        match charged {
            "app" => Some(Payer::App),
            "user" => Some(Payer::User { id, on_behalf_of }),
            "agent" => Some(Payer::Agent { id, on_behalf_of }),
            _ => None,
        }
    }
}

/// One counter of a tenant: an app, an hour (UTC), a meter and who pays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Counter {
    /// The start of the hour.
    pub hour: OffsetDateTime,
    pub app: NodeId,
    pub meter: Meter,
    pub payer: Payer,
}

/// One costly action ([`Meter::is_event`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EventRow {
    pub id: Uuid,
    pub app: NodeId,
    pub deployment: Option<Uuid>,
    pub meter: Meter,
    pub payer: Payer,
    pub quantity: i64,
    pub at: OffsetDateTime,
}

/// What one process adds to one tenant's usage in one write. The ID makes the write safe to
/// repeat: a store adds a batch at most once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Batch {
    pub id: Uuid,
    pub tenant: TenantId,
    pub made_at: OffsetDateTime,
    pub counters: BTreeMap<Counter, i64>,
    pub events: Vec<EventRow>,
}

impl Batch {
    /// Too old to be sent ([`BATCH_LIFE`]).
    pub fn is_expired(&self, now: OffsetDateTime) -> bool {
        now - self.made_at >= BATCH_LIFE
    }
}

/// An app that a cap suspended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Suspension {
    pub tenant: TenantId,
    pub app: NodeId,
}

/// What [`UsageStore::claim_storage_day`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageClaim {
    /// The caller measures, and stores the result with this claim.
    Mine(Uuid),
    /// Another caller measures. When it does not finish, its claim runs out.
    Held,
    /// The day is measured.
    Done,
}

/// Holds the suspensions of a space for one process at a time ([`UsageStore::lock_space`]).
pub type SpaceLock = Box<dyn std::any::Any + Send>;

/// The sums per meter of a tenant over a time range.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Totals(pub BTreeMap<Meter, i64>);

impl Totals {
    pub fn get(&self, meter: Meter) -> i64 {
        self.0.get(&meter).copied().unwrap_or(0)
    }

    /// Instance seconds of live apps and of previews together.
    pub fn instance_seconds(&self) -> i64 {
        self.get(Meter::InstanceSeconds)
            .saturating_add(self.get(Meter::PreviewInstanceSeconds))
    }

    pub(super) fn add(&mut self, meter: Meter, quantity: i64) {
        let v = self.0.entry(meter).or_insert(0);
        *v = v.saturating_add(quantity);
    }
}

/// Where the usage of apps is stored: in memory, or in Postgres (migration 0047). Every call
/// that names a tenant reads and writes only that tenant's rows; the others are platform jobs.
#[async_trait]
pub trait UsageStore: Send + Sync {
    /// Adds a batch in one unit. `false` (and no change) when the batch was added before.
    async fn apply(&self, batch: &Batch) -> Result<bool>;

    /// The sums per meter of `tenant` over the hours in `[from, to)`.
    async fn totals(
        &self,
        tenant: TenantId,
        from: OffsetDateTime,
        to: OffsetDateTime,
    ) -> Result<Totals>;

    /// The counters of `tenant` over the hours in `[from, to)`, in the order of [`Counter`].
    async fn counters(
        &self,
        tenant: TenantId,
        from: OffsetDateTime,
        to: OffsetDateTime,
    ) -> Result<Vec<(Counter, i64)>>;

    /// The recorded actions of an app, newest first, at most `limit`.
    async fn events(&self, tenant: TenantId, app: NodeId, limit: u32) -> Result<Vec<EventRow>>;

    /// The sums of every tenant with usage in `[from, to)` (the check of the hard caps).
    async fn all_totals(
        &self,
        from: OffsetDateTime,
        to: OffsetDateTime,
    ) -> Result<BTreeMap<TenantId, Totals>>;

    /// Adds the requests of the counting slots to the counters of [`Meter::Requests`], in one
    /// unit: for each slot and hour only what is new ([`super::requests::merge`]). The caller has checked that the deployments are the tenant's.
    async fn add_slots(&self, tenant: TenantId, slots: &SlotCounts) -> Result<()>;

    /// Adds the seconds of each run that the store has not counted yet, in one unit.
    async fn add_runs(&self, tenant: TenantId, runs: &[RunUse]) -> Result<()>;

    /// Takes the storage snapshot of `day` for one caller, until the claim is older than
    /// [`SNAPSHOT_LEASE`] and not finished.
    async fn claim_storage_day(
        &self,
        tenant: TenantId,
        day: Date,
        now: OffsetDateTime,
    ) -> Result<StorageClaim>;

    /// Stores the measured bytes of `day`. `false` (and no change) when another caller took the
    /// claim over since.
    async fn put_storage_day(
        &self,
        tenant: TenantId,
        day: Date,
        claim: Uuid,
        bytes: i64,
    ) -> Result<bool>;

    /// The bytes of the newest finished snapshot.
    async fn storage_bytes(&self, tenant: TenantId) -> Result<Option<i64>>;

    /// Waits until no other process changes the suspensions of `tenant`, and keeps others out
    /// until the lock is dropped. A suspension and the state of its app are two writes; under
    /// this lock an opposite change of another replica never comes between them (Kimi review
    /// of I-8, finding 4).
    async fn lock_space(&self, tenant: TenantId) -> Result<SpaceLock>;

    /// The apps that a hard cap suspended, of every tenant.
    async fn suspensions(&self) -> Result<Vec<Suspension>>;

    async fn add_suspension(&self, s: Suspension) -> Result<()>;

    async fn remove_suspension(&self, s: Suspension) -> Result<()>;

    /// Forgets the batches, slots and runs that nobody sends any more at `now`
    /// ([`BATCH_MEMORY`], [`SLOT_MEMORY`], [`RUN_MEMORY`]). The counters stay.
    async fn prune(&self, now: OffsetDateTime) -> Result<u64>;
}
