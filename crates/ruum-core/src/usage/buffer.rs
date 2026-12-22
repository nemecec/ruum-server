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
//! database) a new counter is refused; counters that wait already go on.

use super::quota::{Quota, Room};
use super::store::{Batch, Counter, EventRow, Payer, UsageStore};
use super::{UsageEvent, UsageSink, hour_of};
use crate::error::{Error, Result};
use crate::ids::TenantId;
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Default)]
struct Buffer {
    open: HashMap<TenantId, Batch>,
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
            let open = std::mem::take(&mut b.open);
            b.sent.extend(open.into_values().map(|batch| {
                Arc::new(Batch {
                    made_at: now,
                    ..batch
                })
            }));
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

#[async_trait]
impl UsageSink for BufferedSink {
    async fn record(&self, event: UsageEvent) -> Result<()> {
        if event.quantity < 0 {
            return Err(Error::Internal(format!(
                "a usage quantity is never negative ({:?}: {})",
                event.meter, event.quantity
            )));
        }
        let payer = Payer::of(event.charged)?;
        let counter = Counter {
            hour: hour_of(event.at),
            app: event.app,
            meter: event.meter,
            payer,
        };
        let mut b = self.lock();
        let known = b
            .open
            .get(&event.tenant)
            .is_some_and(|o| o.counters.contains_key(&counter));
        let new = usize::from(!known) + usize::from(event.meter.is_event());
        if !b.quota.take(event.tenant, new) {
            return Err(Error::Internal(
                "too much usage of the space waits for the store".into(),
            ));
        }
        let open = b.open.entry(event.tenant).or_insert_with(|| Batch {
            id: Uuid::now_v7(),
            tenant: event.tenant,
            made_at: event.at,
            counters: Default::default(),
            events: Vec::new(),
        });
        let v = open.counters.entry(counter).or_insert(0);
        *v = v.saturating_add(event.quantity);
        if event.meter.is_event() {
            open.events.push(EventRow {
                id: Uuid::now_v7(),
                app: event.app,
                deployment: event.deployment,
                meter: event.meter,
                payer,
                quantity: event.quantity,
                at: event.at,
            });
        }
        Ok(())
    }
}
