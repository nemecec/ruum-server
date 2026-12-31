//! Large moves, restores and copies have a limit: how many run at once, for one person and in one
//! space (card HEAVYMOVE).
//!
//! What counts as large ([`LARGE_FROM`]): a move, or a restore into another folder, that carries
//! member links to more items than that (the rights on each are checked), and a copy that makes more
//! nodes than that. Everything else, which is almost every request, takes no turn and is never
//! refused here. A restore to the old place takes no turn either: it asks for no rights on targets,
//! and it is how a failed change puts a node back, so it must not be refused for another change.
//!
//! - A person and all agents that act for the person are one caller, in all spaces together. So one
//!   person with many agents does not take the places of the others in a space.
//! - Over the limit the answer is `429 rate_limited` with `Retry-After`, at once: nothing waits, and
//!   nothing is changed.
//! - The turn is taken after the checks of the caller's rights on the node and on the new parent,
//!   and is held until the operation ends. When the request is dropped in the middle, the operation
//!   ends there, and so does its turn.
//! - Work of several steps that changes something before its move or copy (an overwrite over WebDAV,
//!   the undo of an agent's changes) asks for the place first ([`Admission`], from
//!   [`super::NodeStore::admit`]) and holds it over all steps, so the limit refuses it before its
//!   first change. Only work that was small when it asked, and that others made large meanwhile,
//!   takes its turn at the step, as if it had not asked.
//!
//! The counts are in the memory of each server, as the other limits of the API
//! (`ruum-api/src/limits.rs`, [`crate::issues::limits`]): with `n` servers up to `n` times as many run.
//! That is enough here: the limit is about the work of each server.

use crate::actor::Context;
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::TenantId;
use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// A move, restore or copy with more items than this is large. One bulk check of the engine takes
/// as many. Provisional.
pub const LARGE_FROM: usize = 500;
/// How many large operations of one person run at once. Provisional.
pub const LARGE_PER_CALLER: usize = 1;
/// How many large operations run at once in one space. Provisional.
pub const LARGE_PER_SPACE: usize = 2;

/// Seconds for `Retry-After`. Provisional.
const RETRY_AFTER: u64 = 5;

/// The large operations that run now, by caller and by space.
#[derive(Debug, Default)]
struct Running {
    callers: HashMap<Uuid, usize>,
    spaces: HashMap<TenantId, usize>,
}

/// The limit of one server.
#[derive(Debug)]
pub struct LargeTurns {
    from: std::sync::atomic::AtomicUsize,
    running: Arc<Mutex<Running>>,
}

/// The place of one large operation while it lives.
#[derive(Debug)]
#[must_use = "the turn ends when this is dropped"]
pub struct LargeTurn {
    running: Arc<Mutex<Running>>,
    caller: Uuid,
    space: TenantId,
}

/// The place of work of several steps, for one person in one space. Its holder does the steps one
/// after another. It holds a turn when the work was large at the time of the question; then no step
/// needs one of its own.
#[derive(Debug)]
#[must_use = "the place is given back when this is dropped"]
pub struct Admission {
    caller: Uuid,
    space: TenantId,
    turn: Option<LargeTurn>,
    grows: bool,
}

impl Admission {
    /// An admission without a turn: for small work, and for stores without the limit.
    pub fn small(ctx: &Context) -> Self {
        Self {
            caller: caller_of(ctx),
            space: ctx.tenant,
            turn: None,
            grows: false,
        }
    }

    /// For work whose own steps can make a later step large (an undo that brings links back into a
    /// folder before it moves the folder): such a step is counted while it runs, and never refused.
    pub fn may_grow(mut self) -> Self {
        self.grows = true;
        self
    }

    /// Whether it holds a turn.
    pub fn is_large(&self) -> bool {
        self.turn.is_some()
    }
}

/// The person of the context, also for an agent that acts for the person.
fn caller_of(ctx: &Context) -> Uuid {
    ctx.actor
        .effective_user()
        .map_or(ctx.actor.actor.id.0, |u| u.0)
}

impl Default for LargeTurns {
    fn default() -> Self {
        Self {
            from: std::sync::atomic::AtomicUsize::new(LARGE_FROM),
            running: Arc::default(),
        }
    }
}

impl LargeTurns {
    /// Sets the number of items above which an operation is large (tests use a small one).
    pub fn set_from(&self, n: usize) {
        self.from.store(n, std::sync::atomic::Ordering::Relaxed);
    }

    /// The turn of an operation with `items` items: `None` for a small one, `429` when the caller
    /// or the space has no place left.
    pub fn take(&self, ctx: &Context, items: usize) -> Result<Option<LargeTurn>> {
        if !self.is_large(items) {
            return Ok(None);
        }
        let caller = caller_of(ctx);
        let space = ctx.tenant;
        let mut r = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if r.callers
            .get(&caller)
            .is_some_and(|n| *n >= LARGE_PER_CALLER)
        {
            return Err(busy("you or an agent of yours already run"));
        }
        if r.spaces.get(&space).is_some_and(|n| *n >= LARGE_PER_SPACE) {
            return Err(busy("other people in this space already run"));
        }
        Ok(Some(self.enter(&mut r, caller, space)))
    }

    /// The place of work of several steps whose largest step has `items` items, or `429` as
    /// [`Self::take`].
    pub fn admit(&self, ctx: &Context, items: usize) -> Result<Admission> {
        Ok(Admission {
            turn: self.take(ctx, items)?,
            ..Admission::small(ctx)
        })
    }

    /// The turn of one operation, which can be a step of admitted work. When the work holds a turn,
    /// the step takes no second one. Else it is [`Self::take`], but for [`Admission::may_grow`].
    pub fn take_in(
        &self,
        ctx: &Context,
        held: Option<&Admission>,
        items: usize,
    ) -> Result<Option<LargeTurn>> {
        let Some(held) = held else {
            return self.take(ctx, items);
        };
        if (held.caller, held.space) != (caller_of(ctx), ctx.tenant) {
            return Err(Error::Internal(
                "nodes: the admission of another caller or space".into(),
            ));
        }
        if held.is_large() || !self.is_large(items) {
            return Ok(None);
        }
        if !held.grows {
            return self.take(ctx, items);
        }
        let mut r = self.running.lock().unwrap_or_else(|e| e.into_inner());
        Ok(Some(self.enter(&mut r, held.caller, held.space)))
    }

    fn is_large(&self, items: usize) -> bool {
        items > self.from.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn enter(&self, r: &mut Running, caller: Uuid, space: TenantId) -> LargeTurn {
        *r.callers.entry(caller).or_default() += 1;
        *r.spaces.entry(space).or_default() += 1;
        LargeTurn {
            running: self.running.clone(),
            caller,
            space,
        }
    }
}

impl Drop for LargeTurn {
    fn drop(&mut self) {
        let mut r = self.running.lock().unwrap_or_else(|e| e.into_inner());
        leave(&mut r.callers, &self.caller);
        leave(&mut r.spaces, &self.space);
    }
}

/// Counts one less, and forgets a key that has none left: the maps hold only what runs now.
fn leave<K: Eq + Hash>(counts: &mut HashMap<K, usize>, key: &K) {
    if let Some(n) = counts.get_mut(key) {
        *n -= 1;
        if *n == 0 {
            counts.remove(key);
        }
    }
}

fn busy(who: &str) -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::RateLimited,
            format!("{who} a large move, restore or copy"),
        )
        .with_hint("wait until it ends, then try again")
        .with_retry_after(RETRY_AFTER),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actor::{Actor, PrincipalKind, PrincipalRef};
    use crate::ids::{PrincipalId, UserId};

    fn person(tenant: TenantId, user: UserId) -> Context {
        Context {
            tenant,
            actor: Actor::user(user),
            scope: None,
            idempotency_key: None,
        }
    }

    #[test]
    fn large_operations_have_a_limit_per_person_and_per_space() {
        let turns = LargeTurns::default();
        let (a, b) = (TenantId::new(), TenantId::new());
        let (one, two, three) = (UserId::new(), UserId::new(), UserId::new());
        let large = LARGE_FROM + 1;
        let refused = |ctx: &Context| {
            let Err(Error::Api(e)) = turns.take(ctx, large) else {
                panic!("not refused");
            };
            assert_eq!(e.code, ErrorCode::RateLimited);
            assert!(e.retry_after.is_some_and(|s| s > 0));
        };

        let first = turns.take(&person(a, one), large).unwrap();
        assert!(first.is_some());
        // The same person: refused, also in another space and through an agent.
        refused(&person(a, one));
        refused(&person(b, one));
        let mut agent = person(a, one);
        agent.actor = Actor {
            actor: PrincipalRef {
                kind: PrincipalKind::Agent,
                id: PrincipalId(Uuid::now_v7()),
            },
            on_behalf_of: Some(one),
        };
        refused(&agent);
        // Small operations take no turn and are never refused.
        assert!(turns.take(&person(a, one), LARGE_FROM).unwrap().is_none());

        // Another person takes the second place of the space; then the space is full, and another
        // space is not.
        let second = turns.take(&person(a, two), large).unwrap();
        refused(&person(a, three));
        let elsewhere = turns.take(&person(b, three), large).unwrap();
        assert!(elsewhere.is_some());
        drop(elsewhere);

        // A turn that ends makes room, and nothing stays behind.
        drop(first);
        let third = turns.take(&person(a, three), large).unwrap();
        assert!(third.is_some());
        drop((second, third));
        let r = turns.running.lock().unwrap();
        assert!(r.callers.is_empty() && r.spaces.is_empty());
    }

    #[test]
    fn a_step_of_admitted_work_takes_no_second_turn() {
        let turns = LargeTurns::default();
        let (a, b) = (TenantId::new(), TenantId::new());
        let me = person(a, UserId::new());
        let large = LARGE_FROM + 1;
        let refused = |ctx: &Context| matches!(turns.take(ctx, large), Err(Error::Api(_)));

        // Large work holds one turn; its steps take no second one.
        let held = turns.admit(&me, large).unwrap();
        assert!(held.is_large());
        assert!(turns.take_in(&me, Some(&held), large).unwrap().is_none());
        assert!(refused(&me));
        assert!(turns.admit(&me, large).is_err());
        // The admission is for its caller and its space only.
        for other in [
            person(a, UserId::new()),
            Context {
                tenant: b,
                ..me.clone()
            },
        ] {
            let got = turns.take_in(&other, Some(&held), large);
            assert!(matches!(got, Err(Error::Internal(_))));
        }
        drop(held);

        // Work that was small when it was admitted: a step that is large now needs a turn, and is
        // only counted when the work itself can make it large.
        let held = turns.admit(&me, LARGE_FROM).unwrap();
        assert!(!held.is_large());
        let other = turns.take(&me, large).unwrap();
        assert!(
            turns
                .take_in(&me, Some(&held), LARGE_FROM)
                .unwrap()
                .is_none()
        );
        assert!(turns.take_in(&me, Some(&held), large).is_err());
        let held = held.may_grow();
        let step = turns.take_in(&me, Some(&held), large).unwrap();
        assert!(step.is_some());
        drop(other);
        assert!(refused(&me));
        drop((step, held));
        assert!(!refused(&me));
        let r = turns.running.lock().unwrap();
        assert!(r.callers.is_empty() && r.spaces.is_empty());
    }
}
