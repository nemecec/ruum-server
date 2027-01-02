//! Metering of web apps (`docs/DESIGN.md`, section 21; `docs/STEP3.md`, "Costs and metering").
//!
//! [`UsageSink`] is a module border (card W-1): every area emits its own meters through it as it
//! is built (review RC-10), and card I-8 stores and aggregates them. This file holds the trait,
//! the event type and an in-memory counting sink for tests; the rest of the module is card I-8:
//!
//! - [`buffer`]: the sink of a server process, which adds up in memory and writes in batches;
//! - [`store`], [`memory`], [`postgres`]: the stored counters per app, meter, payer and hour;
//! - [`runtime`]: the records of the runtime driver, the builder and the egress proxy;
//! - [`requests`]: the request counts that the gateways report;
//! - [`quota`]: how much of a tenant may wait in memory;
//! - [`caps`]: the hard caps of a space (all off until the person sets numbers);
//! - [`service`]: the periodic work, `Usage.apps` of `getLimits`, and what a cap stops.
//!
//! Rules that the types keep:
//!
//! - An event names the tenant, the app and who pays ([`Charged`]): the app (live traffic,
//!   instances, egress, storage, telemetry) or the deployer (previews, builds, checks,
//!   migrations), as the actor pair of the deploy, so agent budgets and hard caps work (21.5).
//! - **Visitors are never recorded** (pairwise personal data; 21.5). [`Charged`] has no variant
//!   for a visitor, and an event has no field for one. A meter of live traffic is charged to the
//!   app; the publish actor is metadata only and is not part of the event.
//! - Quantities are whole units of the meter (seconds, bytes, requests, runs).

use crate::actor::{Actor, PrincipalKind};
use crate::error::{Error, Result};
use crate::ids::{NodeId, TenantId};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Mutex;
use time::OffsetDateTime;
use uuid::Uuid;

pub mod buffer;
pub mod caps;
pub mod memory;
pub mod postgres;
pub mod quota;
pub mod requests;
pub mod runtime;
pub mod service;
#[cfg(test)]
mod service_tests;
pub mod store;
#[cfg(test)]
mod store_tests;
#[cfg(test)]
mod tests;

pub use service::{AppUsage, EventUsage, UsageParts, UsageService};

/// The start of the hour (UTC) of `at`.
pub fn hour_of(at: OffsetDateTime) -> OffsetDateTime {
    let at = at.to_offset(time::UtcOffset::UTC);
    at.replace_time(time::Time::from_hms(at.hour(), 0, 0).unwrap_or(time::Time::MIDNIGHT))
}

/// The start of the month (UTC) of `at`.
pub fn month_of(at: OffsetDateTime) -> OffsetDateTime {
    let d = at.to_offset(time::UtcOffset::UTC).date();
    d.replace_day(1).unwrap_or(d).midnight().assume_utc()
}

/// The meters of step 3 (the table of `docs/STEP3.md`, "Costs and metering"). An open set: later
/// steps add meters, so match with a wildcard arm.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Meter {
    /// Instance seconds of live app sandboxes (the app; runtime driver).
    InstanceSeconds,
    /// Memory of live app sandboxes, in megabyte seconds (the app; runtime driver).
    MemoryMbSeconds,
    /// Instance seconds of previews (the deployer; runtime driver).
    PreviewInstanceSeconds,
    /// Build seconds of `node22` images (the deployer; builder).
    BuildSeconds,
    /// Headless browser seconds of post-deploy checks (the deployer; apps area).
    CheckSeconds,
    /// Migrations run at deploy (the deployer; apps area).
    Migrations,
    /// Requests through the gateway (the app; gateway).
    Requests,
    /// Egress bytes (the app; a preview's egress the deployer; egress proxy).
    EgressBytes,
    /// Image, static and archive storage, a daily snapshot (the app; blob store).
    StorageBytes,
    /// Telemetry bytes ingested and stored (the app; processor).
    TelemetryBytes,
    /// Events that an app published and that had a subscriber (the publisher; `publishAppEvent`).
    EventMessages,
    /// Tries to deliver an event that called the app, also the failed ones (the receiver; the delivery).
    EventDeliveries,
    /// The stored events of an app with their rows, a daily snapshot (the publisher; this module).
    EventBytes,
    /// Certificates of custom domains (the app; gateway).
    DomainCertificates,
}

impl Meter {
    const ALL: [Meter; 14] = [
        Meter::InstanceSeconds,
        Meter::MemoryMbSeconds,
        Meter::PreviewInstanceSeconds,
        Meter::BuildSeconds,
        Meter::CheckSeconds,
        Meter::Migrations,
        Meter::Requests,
        Meter::EgressBytes,
        Meter::StorageBytes,
        Meter::TelemetryBytes,
        Meter::EventMessages,
        Meter::EventDeliveries,
        Meter::EventBytes,
        Meter::DomainCertificates,
    ];

    /// The stored name (the serialized one).
    pub fn as_str(self) -> &'static str {
        match self {
            Meter::InstanceSeconds => "instance_seconds",
            Meter::MemoryMbSeconds => "memory_mb_seconds",
            Meter::PreviewInstanceSeconds => "preview_instance_seconds",
            Meter::BuildSeconds => "build_seconds",
            Meter::CheckSeconds => "check_seconds",
            Meter::Migrations => "migrations",
            Meter::Requests => "requests",
            Meter::EgressBytes => "egress_bytes",
            Meter::StorageBytes => "storage_bytes",
            Meter::TelemetryBytes => "telemetry_bytes",
            Meter::EventMessages => "event_messages",
            Meter::EventDeliveries => "event_deliveries",
            Meter::EventBytes => "event_bytes",
            Meter::DomainCertificates => "domain_certificates",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.as_str() == s)
    }

    /// A costly, countable action: each one is stored, next to its counter (design 21.2).
    pub fn is_event(self) -> bool {
        matches!(
            self,
            Meter::BuildSeconds
                | Meter::CheckSeconds
                | Meter::Migrations
                | Meter::DomainCertificates
        )
    }
}

/// Who pays for an event. There is no variant for a visitor of an app: visitors are never
/// recorded in meters (design 21.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Charged {
    /// The app and its space (live traffic, instances, egress, storage, telemetry).
    App,
    /// The principal pair of the deploy (previews, builds, checks, migrations): a user, or an
    /// agent with the user it acts for.
    Deployer { actor: Actor },
}

impl Charged {
    /// The deployer of a deploy. Only users and agents deploy; any other principal (a share
    /// link, an app) is refused, so no other kind of principal ever reaches a meter.
    pub fn deployer(actor: Actor) -> Result<Self> {
        match actor.actor.kind {
            PrincipalKind::User | PrincipalKind::Agent => Ok(Charged::Deployer { actor }),
            other => Err(Error::Internal(format!(
                "a {other:?} is not a deployer and is never charged"
            ))),
        }
    }
}

/// One metering event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UsageEvent {
    pub tenant: TenantId,
    /// The app node.
    pub app: NodeId,
    /// The deployment, when the meter belongs to one (a preview, a build, a check).
    pub deployment: Option<Uuid>,
    pub charged: Charged,
    pub meter: Meter,
    /// Whole units of the meter; never negative.
    pub quantity: i64,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

/// Where the areas send their meters: [`buffer::BufferedSink`] on a server.
#[async_trait]
pub trait UsageSink: Send + Sync {
    /// Records one event. A negative quantity is refused.
    async fn record(&self, event: UsageEvent) -> Result<()>;

    /// Takes the room for one event before work that must not happen without its usage and that
    /// cannot be undone (the ingest files issues before it charges, card TELE-KEEP). After this the
    /// event can always be recorded ([`HeldUsage::commit`]); without the commit nothing is
    /// recorded and the room is free again. A sink that cannot promise this refuses, as this
    /// default does.
    async fn hold(&self, event: UsageEvent) -> Result<Box<dyn HeldUsage + '_>> {
        Err(Error::Internal(format!(
            "this usage sink holds no room ({:?})",
            event.meter
        )))
    }
}

/// An event that [`UsageSink::hold`] accepted. Dropped without a commit, it is not recorded.
pub trait HeldUsage: Send {
    fn commit(self: Box<Self>);
}

/// The key of one counter of [`MemoryUsageSink`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CounterKey {
    pub tenant: TenantId,
    pub app: NodeId,
    /// `None` for the app; the actor pair of the deployer otherwise.
    pub deployer: Option<(String, Uuid, Option<Uuid>)>,
    pub meter: Meter,
}

/// A sink that adds up the quantities per tenant, app, payer and meter. For tests.
#[derive(Default)]
pub struct MemoryUsageSink {
    counters: Mutex<BTreeMap<CounterKey, i64>>,
    events: Mutex<usize>,
}

impl MemoryUsageSink {
    pub fn new() -> Self {
        Self::default()
    }

    fn add(&self, event: &UsageEvent) {
        let key = key_of(event.tenant, event.app, event.charged, event.meter);
        *self
            .counters
            .lock()
            .expect("usage lock")
            .entry(key)
            .or_insert(0) += event.quantity;
        *self.events.lock().expect("usage lock") += 1;
    }

    /// The sum of one counter.
    pub fn total(&self, tenant: TenantId, app: NodeId, charged: Charged, meter: Meter) -> i64 {
        let key = key_of(tenant, app, charged, meter);
        self.counters
            .lock()
            .expect("usage lock")
            .get(&key)
            .copied()
            .unwrap_or(0)
    }

    /// Every counter of a tenant.
    pub fn counters(&self, tenant: TenantId) -> Vec<(CounterKey, i64)> {
        self.counters
            .lock()
            .expect("usage lock")
            .iter()
            .filter(|(k, _)| k.tenant == tenant)
            .map(|(k, v)| (k.clone(), *v))
            .collect()
    }

    /// The number of events recorded.
    pub fn events(&self) -> usize {
        *self.events.lock().expect("usage lock")
    }
}

fn key_of(tenant: TenantId, app: NodeId, charged: Charged, meter: Meter) -> CounterKey {
    CounterKey {
        tenant,
        app,
        deployer: match charged {
            Charged::App => None,
            Charged::Deployer { actor } => Some((
                format!("{:?}", actor.actor.kind),
                actor.actor.id.0,
                actor.on_behalf_of.map(|u| u.0),
            )),
        },
        meter,
    }
}

#[async_trait]
impl UsageSink for MemoryUsageSink {
    async fn record(&self, event: UsageEvent) -> Result<()> {
        if event.quantity < 0 {
            return Err(Error::Internal(format!(
                "a usage quantity is never negative ({:?}: {})",
                event.meter, event.quantity
            )));
        }
        self.add(&event);
        Ok(())
    }

    async fn hold(&self, event: UsageEvent) -> Result<Box<dyn HeldUsage + '_>> {
        Ok(Box::new(HeldInMemory { sink: self, event }))
    }
}

struct HeldInMemory<'a> {
    sink: &'a MemoryUsageSink,
    event: UsageEvent,
}

impl HeldUsage for HeldInMemory<'_> {
    fn commit(self: Box<Self>) {
        self.sink.add(&self.event);
    }
}
