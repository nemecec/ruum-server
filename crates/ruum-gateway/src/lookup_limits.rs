//! How many values that Ruum does not know one source may have looked up (card GATEWAY-LOAD,
//! backlog G1A-3 and T-189): host names, custom domains, session cookies, sign-in codes, bearer
//! tokens, partner keys and tokens of calling apps. Each of them costs the database or the core a
//! question, so one client that sends a new value with each request must not take these from
//! everybody else.
//!
//! - **Only what is not valid counts.** The caches keep an answer for about 3 s, so an active
//!   visitor is looked up about 20 times a minute, and an office has one address. A value whose
//!   answer was "unknown" or "not valid" counts once per window, however often it comes; all its
//!   lookups together have a bound [`REPEATS`] times as high.
//! - **A source over its limit** is not looked up: `429` with `Retry-After`. A value that was
//!   valid in this replica within [`KNOWN_TTL`] goes on: so the visitors that share the address
//!   with a flood keep their apps. The lookup itself still decides on each request.
//! - **A burst waits.** Until the first answers are there, nothing is counted. So a source has a
//!   few lookups in progress at once (its IPv6 `/48` no more than one address), the others wait
//!   for a turn, and look at the count again when they get it. A value that was valid waits for the
//!   same turns, so also a source with a good session has a bound while the core is slow. Nobody
//!   waits for long otherwise: a lookup takes milliseconds, and those that wait for the same value
//!   find its answer in the cache.
//! - **A source** is an IPv4 address or an IPv6 `/64`, and also the IPv6 `/48` with
//!   [`NETWORK_FACTOR`] times the allowance ([`crate::reports::address`] says why). It is kept as
//!   a hash with a key of this process, never as an address.
//! - **The tokens of calling apps have no count**, only few checks in progress at once for each
//!   called app. The calls of all apps leave the platform through one address, and the gateway
//!   cannot tell who made a bad token: with a count, one app could lock out another. The core
//!   checks the signature before it asks any store, and has a rate for each caller that is proven.
//!   The checks of one source for all called apps together, and those of all sources, have a bound
//!   too. One called app waits there with its few checks only, so the others get their turns.
//! - **A lookup whose request ended early** counts as one more lookup: a client cannot ask and hang
//!   up without end.
//!
//! The source belongs to the request ([`with_source`], a task-local value). A task that the request
//! starts has none and is not limited: only the recheck of an open WebSocket or long answer
//! ([`crate::recheck`]) looks up anything there, once a second and with the values that the request
//! proved.
//!
//! All numbers are provisional: chosen without real traffic, for the owner to confirm.

use crate::cache::LruTtlMap;
use crate::connections::Warning;
use crate::reports::address::{self, Prefix};
use crate::turns::{InFlight, Turn};
use axum::http::HeaderMap;
use ruum_core::identity::app_sign_in::AppBinding;
use ruum_core::{NodeId, TenantId};
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Provisional: how long a source's values count.
pub const LOOKUP_LIMIT_WINDOW: Duration = Duration::from_secs(60);
/// Provisional: unknown host names and custom domains of one source per window.
pub const UNKNOWN_HOSTS: u32 = 120;
/// Provisional: session cookies and sign-in codes that are not valid, of one source per window.
pub const UNKNOWN_SESSIONS: u32 = 120;
/// Provisional: bearer tokens of one source per window that are no agent's. Higher than the
/// others: an app's own tokens look the same, and those belong to ordinary visitors.
pub const UNKNOWN_BEARERS: u32 = 600;
/// Provisional: partner keys that are not valid, of one source per window.
pub const UNKNOWN_PARTNER_KEYS: u32 = 60;
/// Provisional: all lookups of values that are not valid, as a multiple of the limits above.
pub const REPEATS: u32 = 10;
/// Provisional: the allowance of an IPv6 `/48`, as a multiple of a `/64`'s.
pub const NETWORK_FACTOR: u32 = 8;
/// Provisional: lookups of one source in progress at once that ask the database (its pool has 8
/// connections, `main.rs`).
pub const DATABASE_LOOKUPS_AT_ONCE: usize = 4;
/// Provisional: lookups of one source in progress at once that ask the core.
pub const CORE_LOOKUPS_AT_ONCE: usize = 16;
/// Provisional: checks of the tokens of calling apps in progress at once, of one source for all
/// called apps ([`CORE_LOOKUPS_AT_ONCE`] is the bound for each called app).
pub const APP_CALLS_OF_SOURCE_AT_ONCE: usize = 64;
/// Provisional: the same of all sources, in this replica.
pub const APP_CALLS_AT_ONCE: usize = 128;
/// Provisional: how long a lookup waits for its turn.
pub const LOOKUP_WAIT: Duration = Duration::from_secs(5);
/// Provisional: how long a value that was valid passes a limit of its source.
pub const KNOWN_TTL: Duration = Duration::from_secs(3600);
/// Provisional: the most sources with a count, and the most values that were valid. A full map
/// lets the oldest go.
pub const LOOKUP_LIMIT_MAX: usize = 50_000;

/// What is looked up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Kind {
    Host,
    Session,
    Bearer,
    PartnerKey,
    AppCall,
}

/// The settings of [`LookupLimits`]; the defaults are the constants of this module.
#[derive(Clone, Copy, Debug)]
pub struct LookupLimitsConfig {
    pub window: Duration,
    pub hosts: u32,
    pub sessions: u32,
    pub bearers: u32,
    pub partner_keys: u32,
    pub database_at_once: usize,
    pub core_at_once: usize,
    pub app_calls_of_source_at_once: usize,
    pub app_calls_at_once: usize,
    pub wait: Duration,
    pub known_ttl: Duration,
    pub max: usize,
}

impl Default for LookupLimitsConfig {
    fn default() -> Self {
        Self {
            window: LOOKUP_LIMIT_WINDOW,
            hosts: UNKNOWN_HOSTS,
            sessions: UNKNOWN_SESSIONS,
            bearers: UNKNOWN_BEARERS,
            partner_keys: UNKNOWN_PARTNER_KEYS,
            database_at_once: DATABASE_LOOKUPS_AT_ONCE,
            core_at_once: CORE_LOOKUPS_AT_ONCE,
            app_calls_of_source_at_once: APP_CALLS_OF_SOURCE_AT_ONCE,
            app_calls_at_once: APP_CALLS_AT_ONCE,
            wait: LOOKUP_WAIT,
            known_ttl: KNOWN_TTL,
            max: LOOKUP_LIMIT_MAX,
        }
    }
}

impl LookupLimitsConfig {
    /// The limit of a kind; `None`: it has no count.
    fn limit(&self, kind: Kind) -> Option<u32> {
        match kind {
            Kind::Host => Some(self.hosts),
            Kind::Session => Some(self.sessions),
            Kind::Bearer => Some(self.bearers),
            Kind::PartnerKey => Some(self.partner_keys),
            Kind::AppCall => None,
        }
    }

    fn at_once(&self, kind: Kind) -> usize {
        match kind {
            Kind::Host | Kind::PartnerKey => self.database_at_once,
            Kind::Session | Kind::Bearer | Kind::AppCall => self.core_at_once,
        }
    }
}

type Hash32 = [u8; 32];

/// The source of a request: keyed hashes of its address and of its network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source {
    host: Hash32,
    network: Option<Hash32>,
}

impl Source {
    /// All requests without a known peer together (only a router without connection info).
    const UNKNOWN: Self = Self {
        host: [0; 32],
        network: None,
    };
}

tokio::task_local! {
    static REQUEST_SOURCE: Source;
}

/// Runs `f`, the whole work of a request, with its source.
pub(crate) async fn with_source<F: Future>(source: Source, f: F) -> F::Output {
    REQUEST_SOURCE.scope(source, f).await
}

/// A value to look up.
pub(crate) struct Value {
    kind: Kind,
    /// The hash of the value.
    hash: Hash32,
    /// The called app of [`Value::app_call`].
    called: Option<Hash32>,
}

impl Value {
    fn new(kind: Kind, parts: &[&[u8]]) -> Self {
        let mut h = blake3::Hasher::new();
        h.update(&[kind as u8]);
        for p in parts {
            h.update(&(p.len() as u64).to_le_bytes());
            h.update(p);
        }
        let hash = *h.finalize().as_bytes();
        Self {
            kind,
            hash,
            called: None,
        }
    }

    /// An app's host name or a custom domain.
    pub(crate) fn host(name: &str) -> Self {
        Self::new(Kind::Host, &[name.as_bytes()])
    }

    /// The cookie of an app session.
    pub(crate) fn session(binding: &AppBinding, secret: &str) -> Self {
        Self::new(
            Kind::Session,
            &[binding.app_id.0.as_bytes(), secret.as_bytes()],
        )
    }

    /// The code of a sign-in on an app origin.
    pub(crate) fn code(code: &str) -> Self {
        Self::new(Kind::Session, &[b"code", code.as_bytes()])
    }

    /// A bearer token: of an agent, or an app's own.
    pub(crate) fn bearer(binding: &AppBinding, token: &str) -> Self {
        Self::new(
            Kind::Bearer,
            &[binding.app_id.0.as_bytes(), token.as_bytes()],
        )
    }

    /// The hash of a partner key, for `app`.
    pub(crate) fn partner_key(app: NodeId, hash: &Hash32) -> Self {
        Self::new(Kind::PartnerKey, &[app.0.as_bytes(), hash])
    }

    /// The token of an app that calls `app`.
    pub(crate) fn app_call(app: NodeId, token: &str) -> Self {
        let app = app.0.as_bytes();
        Self {
            called: Some(Self::new(Kind::AppCall, &[app]).hash),
            ..Self::new(Kind::AppCall, &[app, token.as_bytes()])
        }
    }
}

/// Which lookups of a kind share a count or turns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Scope {
    /// All of the source.
    Source,
    /// Those of the source for one called app.
    App(Hash32),
    /// Those of all sources (the hash of the source is zero).
    Everybody,
}

/// Whose count and turns: the kind, the source (or its network), and the scope.
type Bucket = (Kind, Hash32, Scope);

/// What a source sent in its window.
struct Count {
    start: Instant,
    /// The values that were not valid, each once (the first bytes of its hash).
    values: HashSet<u64>,
    /// The lookups that found such a value.
    lookups: u32,
}

#[derive(Default)]
struct Counts {
    of: HashMap<Bucket, Count>,
    /// The buckets by the start of their window.
    order: VecDeque<(Instant, Bucket)>,
}

impl Counts {
    /// The seconds until `bucket` may look up again, when it is over `limit`.
    fn over(&self, bucket: &Bucket, limit: u32, window: Duration, now: Instant) -> Option<u64> {
        let c = self.of.get(bucket)?;
        let left = window.checked_sub(now.duration_since(c.start))?;
        let over = c.values.len() >= limit as usize || c.lookups >= limit.saturating_mul(REPEATS);
        (over && !left.is_zero()).then(|| left.as_secs() + 1)
    }

    /// Counts a lookup, and its value when that was not valid.
    fn count(
        &mut self,
        bucket: Bucket,
        value: Option<u64>,
        window: Duration,
        max: usize,
        now: Instant,
    ) {
        // Ended windows go first; a full map then lets its oldest window go.
        while let Some((start, oldest)) = self.order.front() {
            let full = self.of.len() >= max.max(1) && !self.of.contains_key(&bucket);
            if now.duration_since(*start) < window && !full {
                break;
            }
            self.of.remove(oldest);
            self.order.pop_front();
        }
        let c = self.of.entry(bucket).or_insert_with(|| {
            self.order.push_back((now, bucket));
            Count {
                start: now,
                values: HashSet::new(),
                lookups: 0,
            }
        });
        c.values.extend(value);
        c.lookups = c.lookups.saturating_add(1);
    }
}

/// The limits of the lookups in this replica (see the module docs).
pub struct LookupLimits {
    config: LookupLimitsConfig,
    /// Of this process, so nobody can find an address by trying all of them.
    hash_key: Hash32,
    counts: Mutex<Counts>,
    known: LruTtlMap<Hash32, ()>,
    in_progress: InFlight<Bucket>,
}

/// A lookup that may go on. It holds the source's turn, so give it the answer when that is there.
/// One that is dropped without an answer belongs to a request that ended early, and counts.
pub(crate) struct Lookup<'a> {
    limits: &'a LookupLimits,
    value: Value,
    /// Where a value that is not valid counts, and the factor of the limit there.
    buckets: Vec<(Bucket, u32)>,
    turns: Vec<Turn<'a, Bucket>>,
}

impl Lookup<'_> {
    /// Says whether the value was valid; `None`: the database or the core failed, or the question
    /// goes on with another lookup. That counts nowhere.
    pub(crate) fn answered(mut self, valid: Option<bool>) {
        match valid {
            Some(true) => self.limits.is_valid(&self.value),
            Some(false) => {
                self.limits.known.remove(&self.value.hash);
                let mut first = [0; 8];
                first.copy_from_slice(&self.value.hash[..8]);
                self.count(Some(u64::from_le_bytes(first)));
            }
            None => {}
        }
        self.buckets.clear();
    }

    /// The value was valid, and this request ended it (a sign-out). That counts nowhere.
    pub(crate) fn ended(mut self) {
        self.limits.known.remove(&self.value.hash);
        self.buckets.clear();
    }

    fn count(&self, value: Option<u64>) {
        let c = &self.limits.config;
        if c.limit(self.value.kind).is_none() {
            return;
        }
        let mut counts = self.limits.counts();
        for (bucket, _) in &self.buckets {
            counts.count(*bucket, value, c.window, c.max, Instant::now());
        }
    }
}

impl Drop for Lookup<'_> {
    fn drop(&mut self) {
        // A refused lookup has no turn, and was not sent.
        if !self.turns.is_empty() && !self.buckets.is_empty() {
            self.count(None);
        }
    }
}

impl Default for LookupLimits {
    fn default() -> Self {
        Self::new(LookupLimitsConfig::default())
    }
}

impl LookupLimits {
    pub fn new(config: LookupLimitsConfig) -> Self {
        let mut hash_key = [0u8; 32];
        rand::fill(&mut hash_key[..]);
        Self {
            config,
            hash_key,
            counts: Mutex::default(),
            known: LruTtlMap::new(config.max),
            in_progress: InFlight::new(tokio::sync::Semaphore::MAX_PERMITS),
        }
    }

    fn counts(&self) -> std::sync::MutexGuard<'_, Counts> {
        self.counts.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The source of a request that came from `peer`.
    pub fn source(&self, peer: Option<IpAddr>, headers: &HeaderMap) -> Source {
        let Some((ip, _)) = address::client(peer, headers) else {
            return Source::UNKNOWN;
        };
        // No tenant: the count is about the client, whatever it asks for.
        let key = |p| address::bucket_key(&self.hash_key, TenantId(Uuid::nil()), ip, p);
        Source {
            host: key(Prefix::Host).unwrap_or_default(),
            network: key(Prefix::Network),
        }
    }

    /// `value` was valid: it passes the count of its source from now on, never the turns.
    pub(crate) fn is_valid(&self, value: &Value) {
        if self.config.limit(value.kind).is_some() {
            self.known.put(value.hash, (), self.config.known_ttl);
        }
    }

    /// Tests: forgets what was valid, as a gateway that just started.
    pub fn forget_valid(&self) {
        self.known.clear();
    }

    /// Asks for a lookup of `value` for the current request, before the database or the core is
    /// asked. `Err`: the seconds to wait. Tell the [`Lookup`] the answer.
    pub(crate) async fn enter(&self, value: Value) -> Result<Lookup<'_>, u64> {
        let kind = value.kind;
        let mut lookup = Lookup {
            limits: self,
            value,
            buckets: Vec::new(),
            turns: Vec::new(),
        };
        let Ok(source) = REQUEST_SOURCE.try_with(|s| *s) else {
            return Ok(lookup);
        };
        let of_source = |scope| {
            let network = source.network.map(|n| (kind, n, scope));
            std::iter::once((kind, source.host, scope)).chain(network)
        };
        // A value that was valid counts nowhere, so no count refuses it. The first time that it is
        // not valid (a sign-out, a revoked key) is free.
        let known = self.known.get(&lookup.value.hash).is_some();
        let buckets: Vec<_> = if known {
            Vec::new()
        } else {
            of_source(Scope::Source).zip([1, NETWORK_FACTOR]).collect()
        };
        self.refuse_over(kind, &buckets)?;
        let at_once = self.config.at_once(kind);
        let scope = lookup.value.called.map_or(Scope::Source, Scope::App);
        let mut queues: Vec<_> = of_source(scope).map(|b| (b, at_once)).collect();
        if lookup.value.called.is_some() {
            // The called app's own turn comes first: so it waits for these with few checks only.
            let c = &self.config;
            queues.extend(of_source(Scope::Source).map(|b| (b, c.app_calls_of_source_at_once)));
            queues.push(((kind, [0; 32], Scope::Everybody), c.app_calls_at_once));
        }
        let deadline = tokio::time::Instant::now() + self.config.wait;
        let mut turns = Vec::with_capacity(queues.len());
        for (bucket, at_once) in &queues {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let Some(turn) = self.in_progress.turn(*bucket, *at_once, left).await else {
                static WARNING: Warning = Warning::new();
                if let Some(more) = WARNING.due() {
                    tracing::warn!(target: "ruum::gateway", ?kind, more, "a lookup of a source got no turn");
                }
                return Err(1);
            };
            turns.push(turn);
        }
        // The answers of the lookups before this one are counted now.
        self.refuse_over(kind, &buckets)?;
        (lookup.buckets, lookup.turns) = (buckets, turns);
        Ok(lookup)
    }

    fn refuse_over(&self, kind: Kind, buckets: &[(Bucket, u32)]) -> Result<(), u64> {
        let Some(limit) = self.config.limit(kind) else {
            return Ok(());
        };
        let (window, now) = (self.config.window, Instant::now());
        let counts = self.counts();
        let over = buckets
            .iter()
            .find_map(|(b, factor)| counts.over(b, limit.saturating_mul(*factor), window, now));
        drop(counts);
        let Some(retry_after) = over else {
            return Ok(());
        };
        static WARNING: Warning = Warning::new();
        if let Some(more) = WARNING.due() {
            tracing::warn!(target: "ruum::gateway", ?kind, more, "a source sent too many values that are not valid");
        }
        Err(retry_after)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn source(l: &LookupLimits, addr: &str) -> Source {
        l.source(Some(ip(addr)), &HeaderMap::new())
    }

    /// One lookup of `host` from `addr`: whether it went on.
    async fn ask(l: &LookupLimits, addr: &str, host: &str, valid: bool) -> bool {
        with_source(source(l, addr), async {
            match l.enter(Value::host(host)).await {
                Ok(lookup) => {
                    lookup.answered(Some(valid));
                    true
                }
                Err(retry) => {
                    assert!(retry >= 1);
                    false
                }
            }
        })
        .await
    }

    fn limits(hosts: u32) -> LookupLimits {
        LookupLimits::new(LookupLimitsConfig {
            hosts,
            ..LookupLimitsConfig::default()
        })
    }

    #[tokio::test]
    async fn only_values_that_are_not_valid_count_and_each_source_alone() {
        let l = limits(3);
        for i in 0..100 {
            assert!(ask(&l, "198.51.100.1", &format!("good{i}"), true).await);
        }
        for i in 0..3 {
            assert!(ask(&l, "198.51.100.1", &format!("bad{i}"), false).await);
        }
        assert!(!ask(&l, "198.51.100.1", "bad3", false).await);
        assert!(!ask(&l, "198.51.100.1", "new", true).await);
        // What was valid before goes on, for everybody behind the address.
        assert!(ask(&l, "198.51.100.1", "good7", true).await);
        assert!(ask(&l, "203.0.113.2", "new", true).await);
        // Outside a request nothing is limited.
        assert!(l.enter(Value::host("bad9")).await.is_ok());
    }

    #[tokio::test]
    async fn a_value_that_comes_again_counts_once_but_not_without_end() {
        let l = limits(3);
        for _ in 0..3 * REPEATS - 1 {
            assert!(ask(&l, "198.51.100.1", "old-tab", false).await);
        }
        assert!(ask(&l, "198.51.100.1", "new", false).await);
        assert!(!ask(&l, "198.51.100.1", "old-tab", false).await);
    }

    #[tokio::test]
    async fn a_value_that_ended_is_free_once_and_passes_no_limit_after_that() {
        let l = limits(1);
        assert!(ask(&l, "198.51.100.1", "a", true).await);
        assert!(ask(&l, "198.51.100.1", "a", false).await);
        assert!(ask(&l, "198.51.100.1", "a", false).await);
        assert!(!ask(&l, "198.51.100.1", "a", false).await);
    }

    #[tokio::test]
    async fn a_limit_ends_with_its_window() {
        let l = LookupLimits::new(LookupLimitsConfig {
            hosts: 1,
            window: Duration::from_millis(300),
            ..LookupLimitsConfig::default()
        });
        assert!(ask(&l, "198.51.100.1", "a", false).await);
        assert!(!ask(&l, "198.51.100.1", "b", false).await);
        tokio::time::sleep(Duration::from_millis(350)).await;
        assert!(ask(&l, "198.51.100.1", "b", false).await);
        assert_eq!(l.counts().of.len(), 1);
        assert_eq!(l.counts().order.len(), 1);
    }

    /// A client gets a whole `/48` of IPv6 easily: it counts as one source with a larger allowance.
    #[tokio::test]
    async fn an_ipv6_network_has_a_limit_too() {
        let l = limits(2);
        let mut passed = 0;
        for i in 0..40 {
            let addr = format!("2001:db8:7:{i:x}::1");
            passed += usize::from(ask(&l, &addr, &format!("bad{i}"), false).await);
        }
        assert_eq!(passed, 2 * NETWORK_FACTOR as usize);
        assert!(ask(&l, "2001:db8:8::1", "other", false).await);
    }

    #[tokio::test]
    async fn a_burst_stops_before_its_answers_are_counted() {
        let l = Arc::new(limits(5));
        let (now, most, all) = <(Arc<AtomicUsize>, Arc<AtomicUsize>, Arc<AtomicUsize>)>::default();
        let mut tasks = Vec::new();
        for i in 0..200 {
            let (l, now, most, all) = (l.clone(), now.clone(), most.clone(), all.clone());
            tasks.push(tokio::spawn(async move {
                with_source(source(&l, "198.51.100.1"), async {
                    if let Ok(lookup) = l.enter(Value::host(&format!("bad{i}"))).await {
                        most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                        all.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        now.fetch_sub(1, Ordering::SeqCst);
                        lookup.answered(Some(false));
                    }
                })
                .await;
            }));
        }
        for t in tasks {
            t.await.unwrap();
        }
        assert_eq!(most.load(Ordering::SeqCst), DATABASE_LOOKUPS_AT_ONCE);
        assert!(all.load(Ordering::SeqCst) < 5 + DATABASE_LOOKUPS_AT_ONCE);
        assert_eq!(l.in_progress.keys(), 0);
    }

    /// The calls of all apps come from one address, and a bad token can name any caller: so bad
    /// tokens never refuse a call. They only wait for each other, for each called app alone.
    #[tokio::test]
    async fn bad_tokens_of_one_app_do_not_stop_the_calls_of_others() {
        let l = LookupLimits::new(LookupLimitsConfig {
            wait: Duration::from_millis(50),
            ..LookupLimitsConfig::default()
        });
        let from = source(&l, "198.51.100.1");
        let (called, other) = (NodeId::new(), NodeId::new());
        let call = async |app: NodeId, token: String| {
            with_source(from, l.enter(Value::app_call(app, &token)))
                .await
                .ok()
        };
        for n in 0..5000 {
            let bad = call(called, format!("bad{n}")).await;
            bad.expect("a bad token").answered(Some(false));
        }
        assert!(call(called, "good".into()).await.is_some());
        let mut held = Vec::new();
        for n in 0..2 * CORE_LOOKUPS_AT_ONCE {
            held.extend(call(called, format!("slow{n}")).await);
        }
        assert_eq!(held.len(), CORE_LOOKUPS_AT_ONCE);
        assert!(call(other, "good".into()).await.is_some());
    }

    /// Bad tokens for many called apps: the checks of one source, and those of all sources, have a
    /// bound, and the turn of an app that waits comes when others end.
    #[tokio::test]
    async fn the_calls_to_many_apps_have_a_bound_together() {
        let l = LookupLimits::new(LookupLimitsConfig {
            wait: Duration::from_millis(50),
            ..LookupLimitsConfig::default()
        });
        let hold = async |from: &str, held: &mut Vec<_>| {
            // More apps than fit, each with all the checks that it may have.
            for _ in 0..APP_CALLS_OF_SOURCE_AT_ONCE / CORE_LOOKUPS_AT_ONCE + 1 {
                let app = NodeId::new();
                let calls = (0..CORE_LOOKUPS_AT_ONCE).map(|n| {
                    let value = Value::app_call(app, &format!("bad{n}"));
                    with_source(source(&l, from), l.enter(value))
                });
                let calls = futures::future::join_all(calls).await;
                held.extend(calls.into_iter().filter_map(Result::ok));
            }
        };
        let mut held = Vec::new();
        hold("198.51.100.1", &mut held).await;
        assert_eq!(held.len(), APP_CALLS_OF_SOURCE_AT_ONCE);
        for n in 2..=4 {
            hold(&format!("198.51.100.{n}"), &mut held).await;
        }
        assert_eq!(held.len(), APP_CALLS_AT_ONCE);
        // The places are for app calls only.
        assert!(ask(&l, "198.51.100.1", "good", true).await);
        let good = Value::app_call(NodeId::new(), "good");
        assert!(
            with_source(source(&l, "203.0.113.2"), l.enter(good))
                .await
                .is_err()
        );
        held.truncate(APP_CALLS_AT_ONCE - 1);
        let good = Value::app_call(NodeId::new(), "good");
        let good = with_source(source(&l, "203.0.113.2"), l.enter(good)).await;
        assert!(good.is_ok());
        drop((good, held));
        assert_eq!(l.in_progress.keys(), 0);
    }

    /// A value that was valid passes the count of its source, never the bound of the lookups at
    /// once: the caches keep an answer only when it is there.
    #[tokio::test]
    async fn values_that_were_valid_have_few_lookups_at_once() {
        let l = LookupLimits::new(LookupLimitsConfig {
            hosts: 1,
            wait: Duration::from_millis(50),
            ..LookupLimitsConfig::default()
        });
        assert!(ask(&l, "198.51.100.1", "good", true).await);
        assert!(ask(&l, "198.51.100.1", "bad", false).await);
        assert!(!ask(&l, "198.51.100.1", "bad", false).await);
        let mut held = Vec::new();
        for _ in 0..3 * DATABASE_LOOKUPS_AT_ONCE {
            let from = source(&l, "198.51.100.1");
            held.extend(with_source(from, l.enter(Value::host("good"))).await.ok());
        }
        assert_eq!(held.len(), DATABASE_LOOKUPS_AT_ONCE);
        // Those that ended early count nowhere either.
        drop(held);
        assert!(ask(&l, "198.51.100.1", "good", true).await);
        assert_eq!(l.in_progress.keys(), 0);
    }

    /// A client that hangs up while its value is looked up gets no answer, and is counted all the
    /// same. A failure of the database or the core is nobody's fault.
    #[tokio::test]
    async fn lookups_of_requests_that_ended_early_count() {
        let l = limits(2);
        let start = async |n: u32| {
            with_source(source(&l, "198.51.100.1"), async {
                l.enter(Value::host(&format!("bad{n}"))).await.ok()
            })
            .await
        };
        for n in 0..100 {
            start(n).await.unwrap().answered(None);
        }
        for n in 0..2 * REPEATS {
            drop(start(n).await.unwrap());
        }
        assert!(start(99).await.is_none());
        assert_eq!(l.in_progress.keys(), 0);
    }

    /// The addresses of one IPv6 network have no more lookups at once than one IPv4 address: the
    /// pool of the database has places for others.
    #[tokio::test]
    async fn an_ipv6_network_has_few_lookups_at_once() {
        let l = LookupLimits::new(LookupLimitsConfig {
            wait: Duration::from_millis(50),
            ..LookupLimitsConfig::default()
        });
        let mut held = Vec::new();
        for i in 0..3 * DATABASE_LOOKUPS_AT_ONCE {
            let from = source(&l, &format!("2001:db8:7:{i:x}::1"));
            let value = Value::host(&format!("bad{i}"));
            held.extend(with_source(from, l.enter(value)).await.ok());
        }
        assert_eq!(held.len(), DATABASE_LOOKUPS_AT_ONCE);
        assert!(ask(&l, "2001:db8:8::1", "other", true).await);
    }

    #[tokio::test]
    async fn a_full_map_lets_its_oldest_count_go() {
        let l = LookupLimits::new(LookupLimitsConfig {
            hosts: 1,
            max: 2,
            ..LookupLimitsConfig::default()
        });
        for n in 1..=3 {
            assert!(ask(&l, &format!("198.51.100.{n}"), "bad", false).await);
        }
        assert!(ask(&l, "198.51.100.1", "bad", false).await);
        assert!(!ask(&l, "198.51.100.3", "bad", false).await);
        assert_eq!(l.counts().of.len(), 2);
        assert_eq!(l.counts().order.len(), 2);
    }

    #[test]
    fn the_forwarded_address_counts_only_behind_a_local_proxy() {
        let l = LookupLimits::default();
        let mut xff = HeaderMap::new();
        xff.insert("x-forwarded-for", HeaderValue::from_static("198.51.100.9"));
        let direct = source(&l, "198.51.100.9");
        assert_eq!(l.source(Some(ip("127.0.0.1")), &xff), direct);
        // A public peer cannot choose its source.
        assert_eq!(
            l.source(Some(ip("203.0.113.5")), &xff),
            source(&l, "203.0.113.5")
        );
        assert_ne!(source(&l, "203.0.113.5"), direct);
    }
}
