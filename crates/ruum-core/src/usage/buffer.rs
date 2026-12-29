//! The sink of a server process (card I-8): it adds the events up in memory, and
//! [`BufferedSink::flush`] writes them to the [`UsageStore`]. So a request costs an addition in
//! memory, and an app one row per meter, payer and hour (design 21.2).
//!
//! A flush makes one [`Batch`] per tenant with a new ID and keeps it until the store took it. A
//! batch whose answer was lost goes out again with the same ID and content, and the store adds
//! it at most once. Meters recorded in the meantime go into the next batch. A process that dies
//! loses what it recorded since its last flush (an undercount, never a double count); a clean
//! stop flushes first.
//!
//! What waits is bounded per tenant and in all ([`Room`]). Over it (a long outage of the
//! database) a new counter is refused; counters that wait in the open batch go on (both
//! [`UsageSink::record`] and [`UsageSink::hold`], unless a flush is already waiting to send that
//! batch).

use super::quota::{Quota, Room};
use super::store::{Batch, Counter, EventRow, Payer, UsageStore};
use super::{HeldUsage, UsageEvent, UsageSink, hour_of};
use crate::error::{Error, Result};
use crate::ids::TenantId;
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use time::OffsetDateTime;
use uuid::Uuid;

struct OpenBatch {
    batch: Batch,
    /// Active zero-row holds borrowing an existing counter in `batch`. While non-zero, a flush
    /// leaves this batch in `open` so committing those holds never adds a row past [`Room`].
    pinned: usize,
    /// A flush met this batch while it was pinned; refuse new zero-row pins so the next flush
    /// can take it.
    draining: bool,
}

#[derive(Default)]
struct Buffer {
    open: HashMap<TenantId, OpenBatch>,
    /// Batches that the store may have taken already. They never change.
    sent: Vec<Arc<Batch>>,
    /// The counters and actions of `open` and `sent`.
    quota: Quota,
}

/// What a flush did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flushed {
    pub stored: usize,
    /// Batches that wait for the next flush.
    pub waiting: usize,
}

pub struct BufferedSink {
    store: Arc<dyn UsageStore>,
    buffer: Mutex<Buffer>,
    flushing: tokio::sync::Mutex<()>,
}

impl BufferedSink {
    pub fn new(store: Arc<dyn UsageStore>) -> Self {
        Self::with_room(store, Room::DEFAULT)
    }

    pub fn with_room(store: Arc<dyn UsageStore>, room: Room) -> Self {
        Self {
            store,
            buffer: Mutex::new(Buffer {
                quota: Quota::new(room),
                ..Buffer::default()
            }),
            flushing: tokio::sync::Mutex::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Buffer> {
        self.buffer.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Writes everything recorded so far. A tenant whose write fails does not stop the others.
    pub async fn flush(&self) -> Flushed {
        self.flush_at(crate::now()).await
    }

    pub(super) async fn flush_at(&self, now: OffsetDateTime) -> Flushed {
        let _one = self.flushing.lock().await;
        let batches = {
            let mut b = self.lock();
            let mut keep = HashMap::new();
            for (tenant, mut open) in std::mem::take(&mut b.open) {
                if open.pinned > 0 {
                    open.draining = true;
                    keep.insert(tenant, open);
                } else {
                    b.sent.push(Arc::new(Batch {
                        made_at: now,
                        ..open.batch
                    }));
                }
            }
            b.open = keep;
            b.sent.clone()
        };
        let mut done = Flushed::default();
        for batch in batches {
            if batch.is_expired(now) {
                tracing::error!(target: "ruum::usage", tenant = %batch.tenant,
                    "a usage batch could not be stored for days; it is given up and not counted");
                self.settled(&batch);
                continue;
            }
            match self.store.apply(&batch).await {
                Ok(_) => {
                    done.stored += 1;
                    self.settled(&batch);
                }
                Err(e) => {
                    done.waiting += 1;
                    tracing::warn!(target: "ruum::usage", tenant = %batch.tenant, error = %e,
                        "could not store usage; the next flush sends it again");
                }
            }
        }
        done
    }

    /// Forgets a batch that is not sent again.
    fn settled(&self, batch: &Batch) {
        let mut b = self.lock();
        b.sent.retain(|s| s.id != batch.id);
        b.quota
            .give_back(batch.tenant, batch.counters.len() + batch.events.len());
    }
}

/// The counter of an event; refuses what no counter takes.
fn counter_of(event: &UsageEvent) -> Result<Counter> {
    if event.quantity < 0 {
        return Err(Error::Internal(format!(
            "a usage quantity is never negative ({:?}: {})",
            event.meter, event.quantity
        )));
    }
    Ok(Counter {
        hour: hour_of(event.at),
        app: event.app,
        meter: event.meter,
        payer: Payer::of(event.charged)?,
    })
}

fn no_room() -> Error {
    Error::Internal("too much usage of the space waits for the store".into())
}

impl Buffer {
    /// The rows that an event adds: a counter that is not open yet, and an action.
    fn new_rows(&self, event: &UsageEvent, counter: &Counter) -> usize {
        let known = self
            .open
            .get(&event.tenant)
            .is_some_and(|o| o.batch.counters.contains_key(counter));
        usize::from(!known) + usize::from(event.meter.is_event())
    }

    /// Pins a tenant's open batch so a flush leaves it in `open` until the hold finishes.
    fn pin_open(&mut self, tenant: TenantId) -> bool {
        let Some(open) = self.open.get_mut(&tenant) else {
            return false;
        };
        if open.draining {
            return false;
        }
        open.pinned += 1;
        true
    }

    fn unpin_open(&mut self, tenant: TenantId) {
        if let Some(open) = self.open.get_mut(&tenant) {
            open.pinned = open.pinned.saturating_sub(1);
        }
    }

    /// Adds an event whose rows the quota has already.
    fn add(&mut self, event: &UsageEvent, counter: Counter) {
        let payer = counter.payer;
        let open = self.open.entry(event.tenant).or_insert_with(|| OpenBatch {
            batch: Batch {
                id: Uuid::now_v7(),
                tenant: event.tenant,
                made_at: event.at,
                counters: Default::default(),
                events: Vec::new(),
            },
            pinned: 0,
            draining: false,
        });
        let v = open.batch.counters.entry(counter).or_insert(0);
        *v = v.saturating_add(event.quantity);
        if event.meter.is_event() {
            open.batch.events.push(EventRow {
                id: Uuid::now_v7(),
                app: event.app,
                deployment: event.deployment,
                meter: event.meter,
                payer,
                quantity: event.quantity,
                at: event.at,
            });
        }
    }
}

#[async_trait]
impl UsageSink for BufferedSink {
    async fn record(&self, event: UsageEvent) -> Result<()> {
        let counter = counter_of(&event)?;
        let mut b = self.lock();
        let new = b.new_rows(&event, &counter);
        if !b.quota.take(event.tenant, new) {
            return Err(no_room());
        }
        b.add(&event, counter);
        Ok(())
    }

    /// Holds the rows of a new counter when room is free (so a flush can still take the open
    /// batch before the commit). When the buffer is full, an event that needs no new row (its
    /// counter is already in the open batch and it is not a per-event action) pins that open batch
    /// instead, unless a flush is already draining it; what waits never passes [`Room`].
    async fn hold(&self, event: UsageEvent) -> Result<Box<dyn HeldUsage + '_>> {
        let counter = counter_of(&event)?;
        let rows = 1 + usize::from(event.meter.is_event());
        let mut b = self.lock();
        if b.quota.take(event.tenant, rows) {
            return Ok(Box::new(Held {
                sink: self,
                event,
                counter,
                rows,
                pinned: false,
            }));
        }
        if b.new_rows(&event, &counter) == 0 && b.pin_open(event.tenant) {
            return Ok(Box::new(Held {
                sink: self,
                event,
                counter,
                rows: 0,
                pinned: true,
            }));
        }
        Err(no_room())
    }
}

/// An event with its rows taken from the quota, or pinning its tenant's open batch.
struct Held<'a> {
    sink: &'a BufferedSink,
    event: UsageEvent,
    counter: Counter,
    /// The rows that the quota holds for it and that no batch has yet.
    rows: usize,
    /// Whether this hold pinned its tenant's open batch instead of taking new quota rows.
    pinned: bool,
}

impl HeldUsage for Held<'_> {
    fn commit(mut self: Box<Self>) {
        let sink = self.sink;
        let mut b = sink.lock();
        let new = b.new_rows(&self.event, &self.counter);
        b.add(&self.event, self.counter);
        let back = self.rows.saturating_sub(new);
        if back > 0 {
            b.quota.give_back(self.event.tenant, back);
        }
        self.rows = 0;
        if self.pinned {
            b.unpin_open(self.event.tenant);
            self.pinned = false;
        }
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        if self.rows > 0 || self.pinned {
            let mut b = self.sink.lock();
            if self.rows > 0 {
                b.quota.give_back(self.event.tenant, self.rows);
            }
            if self.pinned {
                b.unpin_open(self.event.tenant);
                self.pinned = false;
            }
        }
    }
}
