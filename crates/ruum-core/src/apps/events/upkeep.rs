//! The upkeep of the event store: a server runs it always, also while the switch of events is off.
//! Several servers may run it at the same time; a tenant's steps take turns by its usage row.

use super::{BATCH, EventStore};
use crate::error::Result;
use std::sync::Arc;
use std::time::Duration;

/// How often the people to erase are looked for. One indexed read when there are none.
pub const ERASE_EVERY: Duration = Duration::from_secs(5);
/// The tenants that one look for people goes over.
pub const ERASE_TENANTS: u32 = 256;
/// Every how many looks the clean-up runs: once a minute.
const CLEAN_EVERY: u32 = 12;
/// The tenants read at a time.
const TENANTS: u32 = 200;
/// The turns of one clean-up. Every tenant gets one step in a turn, so a large one never holds up
/// the others; what is left waits for the next minute.
const TURNS: u32 = 60;

/// Cleans up every tenant that stores something, one step each in turns. A tenant whose step fails
/// is left out until the next round. How many rows changed.
pub async fn clean_all(store: &dyn EventStore, limit: u32) -> Result<u64> {
    let mut changed = 0;
    let mut unfinished = None;
    for _ in 0..TURNS {
        let mut left = Vec::new();
        let mut after = None;
        loop {
            let page = match &unfinished {
                None => store.stored_tenants(after, TENANTS).await?,
                Some(tenants) => Vec::clone(tenants),
            };
            for t in &page {
                match store.clean(*t, limit).await {
                    Ok(n) => {
                        changed += u64::from(n);
                        if n >= limit {
                            left.push(*t);
                        }
                    }
                    Err(e) => {
                        let error = crate::providers::store::error_text(&e);
                        tracing::warn!(tenant = %t, error = %error, "the clean-up of app events will retry");
                    }
                }
            }
            after = page.last().copied();
            if unfinished.is_some() || page.len() < TENANTS as usize {
                break;
            }
        }
        if left.is_empty() {
            break;
        }
        unfinished = Some(left);
    }
    Ok(changed)
}

/// Runs the upkeep for ever.
pub async fn run(store: Arc<dyn EventStore>) {
    let mut tick = tokio::time::interval(ERASE_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut n = 0u32;
    loop {
        tick.tick().await;
        if let Err(e) = store.erase_pending(ERASE_TENANTS).await {
            let error = crate::providers::store::error_text(&e);
            tracing::warn!(error = %error, "the erasure of people from app events will retry");
        }
        if n.is_multiple_of(CLEAN_EVERY)
            && let Err(e) = clean_all(&*store, BATCH).await
        {
            let error = crate::providers::store::error_text(&e);
            tracing::warn!(error = %error, "the clean-up of app events will retry");
        }
        n = n.wrapping_add(1);
    }
}
