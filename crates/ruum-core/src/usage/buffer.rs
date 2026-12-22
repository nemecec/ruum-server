//! The sink of a server process (card I-8): it adds the events up in memory, and
//! [`BufferedSink::flush`] writes them to the [`UsageStore`]. So a request costs an addition in
//! memory, and an app one row per meter, payer and hour (design 21.2).
//!
//! A flush makes one [`Batch`] per tenant with a new ID and keeps it until the store took it. A
//! batch whose answer was lost goes out again with the same ID and content, and the store adds
//! it at most once. Meters recorded in the meantime go into the next batch. A process that dies
//! loses what it recorded since its last flush (an undercount, never a double count); a clean
//! stop flushes first.

use super::store::{Batch, Counter, EventRow, Payer, UsageStore};
use super::{UsageEvent, UsageSink, hour_of};
use crate::error::{Error, Result};
use crate::ids::TenantId;
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// The most counters and actions that wait for the store. Over it (a long outage of the
/// database) a new counter is refused; counters that exist go on.
pub const MAX_WAITING: usize = 100_000;

#[derive(Default)]
struct Buffer {
    open: HashMap<TenantId, Batch>,
    /// Batches that the store may have taken already. They never change.
    sent: Vec<Arc<Batch>>,
    /// The counters and actions of `open` and `sent`.
    rows: usize,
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
    max: usize,
}

impl BufferedSink {
    pub fn new(store: Arc<dyn UsageStore>) -> Self {
        Self::with_max(store, MAX_WAITING)
    }

    pub fn with_max(store: Arc<dyn UsageStore>, max: usize) -> Self {
        Self {
            store,
            buffer: Mutex::default(),
            flushing: tokio::sync::Mutex::default(),
            max,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Buffer> {
        self.buffer.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Writes everything recorded so far. A tenant whose write fails does not stop the others.
    pub async fn flush(&self) -> Flushed {
        let _one = self.flushing.lock().await;
        let batches = {
            let mut b = self.lock();
            let open = std::mem::take(&mut b.open);
            b.sent.extend(open.into_values().map(Arc::new));
            b.sent.clone()
        };
        let mut done = Flushed::default();
        for batch in batches {
            match self.store.apply(&batch).await {
                Ok(_) => {
                    done.stored += 1;
                    let mut b = self.lock();
                    b.sent.retain(|s| s.id != batch.id);
                    b.rows -= batch.counters.len() + batch.events.len();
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
        if new > 0 && b.rows + new > self.max {
            return Err(Error::Internal("too much usage waits for the store".into()));
        }
        b.rows += new;
        let open = b.open.entry(event.tenant).or_insert_with(|| Batch {
            id: Uuid::now_v7(),
            tenant: event.tenant,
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
