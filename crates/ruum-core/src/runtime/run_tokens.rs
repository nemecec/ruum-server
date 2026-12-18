//! The workload token of each run (card RT-TOKEN, backlog T-277).
//!
//! A workload token lives 15 minutes (`crate::apps::workload_tokens::WORKLOAD_TOKEN_LIFETIME`).
//! An instance that scales to zero starts a new run at each wake, often long after its spec was
//! made, so the token of the spec is no good for a later run. Two rules hold for a driver that
//! has a [`RunTokens`] source:
//!
//! - **Every run start gets a fresh token.** The driver asks [`RunTokens::mint`] when a run
//!   starts (Docker: before the container starts, also the first time; Kubernetes: when the
//!   new pod's supervisor takes its launch data), never only the token stored with the
//!   instance. A run whose deployment no longer serves does not start. A token made less than
//!   [`FRESH_FOR`] ago stays (quick wakes do not pile up valid tokens).
//! - **A live run gets a new token before the old one ends.** Once the run's token is
//!   [`RENEW_AFTER`] old ([`renewal_due`]), the driver asks for a new one (Docker: from the run's
//!   own supervision task; Kubernetes: when the sandbox supervisor asks the supervisor listener
//!   for the current token, every 30 s, on the process that follows the run's log). The app
//!   reads the token file at each use.
//!
//! The renewal is bounded: only a live run asks (a stopped run, a run that scaled to zero and a
//! replaced run have no supervision task or pod that could ask), and the source answers
//! `Ok(None)` when the deployment no longer serves, so a retired deployment's run keeps its old
//! token until it expires and the sandbox directory stops it.
//!
//! The source is [`crate::apps::sandboxes::ServingRunTokens`] in the server: the workload token
//! issuer behind a check of the deployment record. There, "serves" also takes in a preview
//! whose stages run (card PREV-START, [`crate::apps::sandboxes::may_run`]): the pipeline's
//! `start` stage launches a new preview before it is ready.

use super::{RuntimeError, SecretValue, WorkloadIdentity};
use async_trait::async_trait;
use std::time::Duration;

/// How old a run's token is when the driver asks for a new one: one third of the lifetime
/// ([`crate::apps::workload_tokens::RENEW_EVERY`]), so a run that misses one renewal (a store
/// error, a busy listener) still has a valid token for two more tries.
pub const RENEW_AFTER: Duration = crate::apps::workload_tokens::RENEW_EVERY;

/// How recently a run's token was made for a new run to keep it (independent Kimi review of
/// RT-TOKEN, finding 2). Every run start still asks the source (so a deployment that no longer
/// serves starts no run), but a token made less than this long ago stays: it has at least
/// 13 minutes to live. So the driver makes at most one token per [`FRESH_FOR`] (and per
/// [`RENEW_AFTER`] while a run lives), and the tokens that are still valid always fit the
/// kept tokens (`redact::MAX_KEPT_TOKENS`): many quick wakes never push a valid token out of
/// the values to redact.
pub const FRESH_FOR: Duration = Duration::from_secs(2 * 60);

/// Whether a run's token made at `made_ms` is still fresh at `now_ms`: a new run keeps it. Fresh
/// is younger than [`FRESH_FOR`], and than the driver's renewal interval `renew_after` (shorter
/// in tests). An unknown time (the spec's token, a seal of an earlier release) is not fresh.
pub fn is_fresh(made_ms: Option<i64>, now_ms: i64, renew_after: Duration) -> bool {
    made_ms.is_some() && !renewal_due(made_ms, now_ms, FRESH_FOR.min(renew_after))
}

/// Where a driver gets the workload token of a run (see the module docs).
#[async_trait]
pub trait RunTokens: Send + Sync {
    /// A new workload token for a run of `identity` that starts or runs now. `Ok(None)` when the
    /// deployment of `identity` no longer serves: the run gets no new token. An error decides
    /// nothing (the driver tries again, or refuses the start).
    async fn mint(&self, identity: &WorkloadIdentity) -> Result<Option<SecretValue>, RuntimeError>;
}

/// Whether a run's token made at `made_ms` (milliseconds since the Unix epoch; `None`: not
/// known, for example a seal of an earlier release) is due for renewal at `now_ms`: when it is
/// `after` old or older. A time in the future (another server process's clock is ahead) counts
/// as made now: it is never due, so two processes whose clocks differ do not renew in turn.
pub fn renewal_due(made_ms: Option<i64>, now_ms: i64, after: Duration) -> bool {
    match made_ms {
        None => true,
        Some(m) => {
            let after = after.as_millis().min(i64::MAX as u128) as i64;
            now_ms.saturating_sub(m) >= after
        }
    }
}

/// A [`RunTokens`] for the driver tests: tokens `rt-<made ms>-<n>` made at the time of a clock
/// the test moves, a switch for "the deployment serves", a switch that makes every mint fail,
/// and a switch that holds the next mint until [`TestRunTokens::release`] (its token is
/// `rt-<made ms>-held-...`). It keeps every token it made.
#[doc(hidden)]
pub struct TestRunTokens {
    pub clock: std::sync::Arc<std::sync::atomic::AtomicI64>,
    pub serving: std::sync::atomic::AtomicBool,
    pub failing: std::sync::atomic::AtomicBool,
    pub hold_next: std::sync::atomic::AtomicBool,
    pub release: tokio::sync::Notify,
    /// How many times a driver asked [`RunTokens::mint`] (also the asks that made no token).
    pub asked: std::sync::atomic::AtomicUsize,
    minted: std::sync::Mutex<Vec<(WorkloadIdentity, String)>>,
}

impl TestRunTokens {
    /// A source whose clock starts at `now_ms`, serving.
    pub fn new(clock: std::sync::Arc<std::sync::atomic::AtomicI64>) -> Self {
        Self {
            clock,
            serving: std::sync::atomic::AtomicBool::new(true),
            failing: std::sync::atomic::AtomicBool::new(false),
            hold_next: std::sync::atomic::AtomicBool::new(false),
            release: tokio::sync::Notify::new(),
            asked: std::sync::atomic::AtomicUsize::new(0),
            minted: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// The tokens made so far, oldest first.
    pub fn minted(&self) -> Vec<String> {
        self.minted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(_, t)| t.clone())
            .collect()
    }

    /// When a token of this source was made (`None` for another token).
    pub fn made_ms(token: &str) -> Option<i64> {
        token.strip_prefix("rt-")?.split('-').next()?.parse().ok()
    }
}

#[async_trait]
impl RunTokens for TestRunTokens {
    async fn mint(&self, identity: &WorkloadIdentity) -> Result<Option<SecretValue>, RuntimeError> {
        use std::sync::atomic::Ordering;
        self.asked.fetch_add(1, Ordering::SeqCst);
        let held = self.hold_next.swap(false, Ordering::SeqCst);
        if held {
            self.release.notified().await;
        }
        if self.failing.load(Ordering::SeqCst) {
            return Err(RuntimeError::Unavailable {
                reason: "the test source fails".to_owned(),
            });
        }
        if !self.serving.load(Ordering::SeqCst) {
            return Ok(None);
        }
        let mut m = self.minted.lock().unwrap_or_else(|e| e.into_inner());
        let token = format!(
            "rt-{}-{}{}-{}",
            self.clock.load(Ordering::SeqCst),
            if held { "held-" } else { "" },
            m.len(),
            uuid::Uuid::now_v7().simple()
        );
        m.push((*identity, token.clone()));
        Ok(Some(SecretValue::new(token)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_due_after_a_third_of_its_life() {
        let after = Duration::from_secs(300);
        assert!(renewal_due(None, 0, after), "an unknown age is due");
        assert!(!renewal_due(Some(1_000), 1_000, after));
        assert!(!renewal_due(Some(1_000), 300_999, after));
        assert!(renewal_due(Some(1_000), 301_000, after));
        assert!(
            !renewal_due(Some(61_000), 1_000, after),
            "made a minute ahead (another server's clock)"
        );
        assert!(
            !renewal_due(Some(10_000_000), 1_000, after),
            "made far ahead: never due, so two clocks do not renew in turn"
        );
    }

    #[test]
    fn the_renewal_leaves_two_tries_before_the_end() {
        let life = crate::apps::workload_tokens::WORKLOAD_TOKEN_LIFETIME;
        assert!(RENEW_AFTER * 3 <= life);
        assert!(
            RENEW_AFTER > Duration::from_secs(30),
            "more than one supervisor poll"
        );
    }

    /// Tokens are made at least [`FRESH_FOR`] apart (the renewal is slower still), so the
    /// tokens valid at one time, plus the spec's token of unknown age and the current one, fit
    /// the kept tokens of the redactors.
    #[test]
    fn the_valid_tokens_fit_the_kept_tokens() {
        let life = crate::apps::workload_tokens::WORKLOAD_TOKEN_LIFETIME;
        assert!(FRESH_FOR <= RENEW_AFTER);
        let made_in_one_life = (life.as_secs() / FRESH_FOR.as_secs()) as usize + 1;
        assert!(made_in_one_life + 1 < crate::runtime::redact::MAX_KEPT_TOKENS);
        assert!(
            !is_fresh(None, 0, RENEW_AFTER),
            "an unknown age is not fresh"
        );
        assert!(is_fresh(Some(1_000), 1_000, RENEW_AFTER));
        assert!(is_fresh(Some(1_000), 120_999, RENEW_AFTER));
        assert!(!is_fresh(Some(1_000), 121_000, RENEW_AFTER));
        assert!(
            !is_fresh(Some(1_000), 3_000, Duration::from_secs(2)),
            "never past the renewal interval"
        );
    }

    #[test]
    fn a_test_token_names_its_time() {
        assert_eq!(TestRunTokens::made_ms("rt-1234-0-abc"), Some(1234));
        assert_eq!(TestRunTokens::made_ms("tok-1234"), None);
    }
}
