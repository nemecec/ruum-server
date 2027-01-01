//! The lookups behind the connection share ([`CoreCallerNetwork`], card SMALL60), on a paused
//! clock and a core whose answers the test sets.

use super::*;
use crate::core_api::{CoreContent, CoreResult};
use ruum_core::apps::runtime_api::wire::*;
use std::collections::HashSet;

/// What the core says about an address.
#[derive(Clone, Copy)]
enum Says {
    Tenant(Option<TenantId>),
    Fails,
    Panics,
}

/// The state of [`Core`].
#[derive(Default)]
struct State {
    says: HashMap<IpAddr, Says>,
    /// Addresses whose lookups wait until they are taken out.
    held: HashSet<IpAddr>,
    asked: Vec<IpAddr>,
    running: Vec<IpAddr>,
    most: usize,
}

#[derive(Default)]
struct Core(Mutex<State>);

impl Core {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    fn says(&self, peer: IpAddr, s: Says) {
        self.state().says.insert(peer, s);
    }

    fn asked(&self, peer: IpAddr) -> usize {
        self.state().asked.iter().filter(|p| **p == peer).count()
    }
}

fn unused<T>() -> CoreResult<T> {
    Err(CoreError("unused".into()))
}

#[async_trait]
impl CoreApi for Core {
    async fn peer_tenant(&self, q: &PeerTenantQuery) -> CoreResult<PeerTenantAnswer> {
        {
            let mut s = self.state();
            s.asked.push(q.peer);
            s.running.push(q.peer);
            s.most = s.most.max(s.running.len());
        }
        // A held lookup ends after a minute, so that a wrong program fails a test and does not hang it.
        let start = Instant::now();
        loop {
            tokio::time::sleep(Duration::from_millis(30)).await;
            let held = self.state().held.contains(&q.peer);
            if !held || start.elapsed() > Duration::from_secs(60) {
                break;
            }
        }
        let says = {
            let mut s = self.state();
            let i = s.running.iter().position(|p| *p == q.peer).unwrap();
            s.running.swap_remove(i);
            s.says.get(&q.peer).copied()
        };
        match says {
            Some(Says::Tenant(tenant)) => Ok(PeerTenantAnswer { tenant }),
            Some(Says::Panics) => panic!("the client has a fault"),
            Some(Says::Fails) => Err(CoreError("the core does not answer".into())),
            None => Ok(PeerTenantAnswer { tenant: None }),
        }
    }
    async fn principal(&self, _: &str, _: &Caller) -> CoreResult<PrincipalAnswer> {
        unused()
    }
    async fn holders(&self, _: &str, _: &HoldersQuery) -> CoreResult<HoldersAnswer> {
        unused()
    }
    async fn exchange(&self, _: &str, _: &ExchangeQuery) -> CoreResult<ExchangeAnswer> {
        unused()
    }
    async fn content(&self, _: &str, _: &ReadQuery) -> CoreResult<Result<CoreContent, Refusal>> {
        unused()
    }
    async fn children(&self, _: &str, _: &ReadQuery) -> CoreResult<Result<ChildPage, Refusal>> {
        unused()
    }
    async fn topic(&self, _: &str, _: &TopicQuery) -> CoreResult<TopicAnswer> {
        unused()
    }
    async fn call_api(&self, _: &str, _: &ApiCallQuery) -> CoreResult<ApiCallAnswer> {
        unused()
    }
    async fn call_done(&self, _: &str, _: &ApiCallDone) -> CoreResult<ApiCallDoneAnswer> {
        unused()
    }
    async fn binding_token(
        &self,
        _: &str,
        _: &BindingTokenQuery,
    ) -> CoreResult<BindingTokenAnswer> {
        unused()
    }
}

fn world() -> (Arc<Core>, Arc<CoreCallerNetwork>) {
    let core = Arc::new(Core::default());
    (core.clone(), Arc::new(CoreCallerNetwork::new(core)))
}

fn tenant() -> TenantId {
    TenantId(Uuid::now_v7())
}

fn addr(space: u8, n: u8) -> IpAddr {
    IpAddr::from([10, 0, space, n])
}

/// `n` connections of `peer` at once; they run until the clock moves.
fn connect(
    net: &Arc<CoreCallerNetwork>,
    peer: IpAddr,
    n: usize,
) -> Vec<tokio::task::JoinHandle<Option<TenantId>>> {
    (0..n)
        .map(|_| {
            let net = net.clone();
            tokio::spawn(async move { net.tenant_of(peer).await })
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn the_connections_of_one_address_share_one_lookup() {
    let (core, net) = world();
    let t = tenant();
    core.says(addr(1, 1), Says::Tenant(Some(t)));
    for c in connect(&net, addr(1, 1), 200) {
        assert_eq!(c.await.unwrap(), Some(t));
    }
    assert_eq!(core.asked(addr(1, 1)), 1);
    // The same address in its IPv6 form is the same address.
    let mapped = IpAddr::V6("::ffff:10.0.1.1".parse().unwrap());
    assert_eq!(net.tenant_of(mapped).await, Some(t));
    assert_eq!(core.asked(addr(1, 1)), 1);
}

/// The first connection goes away while its lookup runs: the others still get the answer.
#[tokio::test(start_paused = true)]
async fn a_lookup_ends_without_the_connection_that_started_it() {
    let (core, net) = world();
    let t = tenant();
    core.says(addr(1, 1), Says::Tenant(Some(t)));
    let first = connect(&net, addr(1, 1), 1).remove(0);
    tokio::time::sleep(Duration::from_millis(10)).await;
    let second = connect(&net, addr(1, 1), 1).remove(0);
    tokio::time::sleep(Duration::from_millis(10)).await;
    first.abort();
    assert_eq!(second.await.unwrap(), Some(t));
    assert_eq!(core.asked(addr(1, 1)), 1);
}

/// One tenant with many connections from many addresses, whose lookups all hang, holds only its
/// share of the places: a known and a new address of other tenants get their answers at once.
#[tokio::test(start_paused = true)]
async fn one_tenants_lookups_do_not_stop_anothers() {
    let (core, net) = world();
    let (a, b, c) = (tenant(), tenant(), tenant());
    for n in 0..40 {
        core.says(addr(1, n), Says::Tenant(Some(a)));
        assert_eq!(net.tenant_of(addr(1, n)).await, Some(a));
    }
    core.says(addr(2, 1), Says::Tenant(Some(b)));
    core.says(addr(3, 1), Says::Tenant(Some(c)));
    assert_eq!(net.tenant_of(addr(2, 1)).await, Some(b));
    tokio::time::sleep(TENANT_TTL).await;
    core.state().held = (0..40).map(|n| addr(1, n)).collect();
    let many: Vec<_> = (0..40)
        .flat_map(|n| connect(&net, addr(1, n), 20))
        .collect();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(core.state().running.len(), LOOKUPS_PER_TENANT);
    let start = Instant::now();
    assert_eq!(net.tenant_of(addr(2, 1)).await, Some(b), "a known address");
    assert_eq!(net.tenant_of(addr(3, 1)).await, Some(c), "a new address");
    assert!(start.elapsed() < Duration::from_millis(200));
    // The lookups that got no turn in time give no tenant, and nothing stays behind.
    core.state().held.clear();
    let got: Vec<_> = futures::future::join_all(many).await;
    assert!(
        got.iter()
            .all(|g| matches!(g, Ok(None)) || *g.as_ref().unwrap() == Some(a))
    );
    assert!(net.tenants.shares().is_empty());
    assert_eq!(net.tenants.places.available_permits(), LOOKUPS);
}

/// How many of `conns` still wait for their answer.
fn waiting(conns: &[tokio::task::JoinHandle<Option<TenantId>>]) -> usize {
    conns.iter().filter(|c| !c.is_finished()).count()
}

/// The connections that wait for the lookups of one tenant are bounded, whatever the number of
/// its addresses; the others are unknown at once. Another tenant's connections still wait for
/// their answer, and a connection that goes away makes room.
#[tokio::test(start_paused = true)]
async fn only_so_many_connections_of_one_tenant_wait() {
    let (core, net) = world();
    let (a, b) = (tenant(), tenant());
    for n in 0..8 {
        core.says(addr(1, n), Says::Tenant(Some(a)));
        assert_eq!(net.tenant_of(addr(1, n)).await, Some(a));
    }
    core.says(addr(2, 1), Says::Tenant(Some(b)));
    assert_eq!(net.tenant_of(addr(2, 1)).await, Some(b));
    tokio::time::sleep(TENANT_TTL).await;
    core.state().held = (0..8).map(|n| addr(1, n)).collect();
    // One address may have all the places to wait: its connections get their answer.
    let mut many = connect(&net, addr(1, 0), WAITING_PER_TENANT);
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(waiting(&many), WAITING_PER_TENANT);
    for n in 1..8 {
        many.extend(connect(&net, addr(1, n), 200));
    }
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(waiting(&many), WAITING_PER_TENANT);
    for c in connect(&net, addr(2, 1), 20) {
        assert_eq!(c.await.unwrap(), Some(b), "another tenant");
    }
    many[0].abort();
    tokio::time::sleep(Duration::from_millis(1)).await;
    many.extend(connect(&net, addr(1, 0), 2));
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(waiting(&many), WAITING_PER_TENANT, "room for one");
    core.state().held.clear();
    let got = futures::future::join_all(many).await;
    let known = got.iter().filter(|g| matches!(g, Ok(Some(t)) if *t == a));
    assert_eq!(known.count(), WAITING_PER_TENANT);
    assert!(net.tenants.shares().is_empty());
}

/// The connections of new addresses have a bound of their own, and a known address does not
/// feel it.
#[tokio::test(start_paused = true)]
async fn only_so_many_connections_of_new_addresses_wait() {
    let (core, net) = world();
    let b = tenant();
    core.says(addr(2, 1), Says::Tenant(Some(b)));
    assert_eq!(net.tenant_of(addr(2, 1)).await, Some(b));
    tokio::time::sleep(TENANT_TTL).await;
    core.state().held = (0..8).map(|n| addr(1, n)).collect();
    let many: Vec<_> = (0..8)
        .flat_map(|n| connect(&net, addr(1, n), 200))
        .collect();
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(waiting(&many), WAITING_NEW);
    assert_eq!(net.tenant_of(addr(2, 1)).await, Some(b), "a known address");
    core.state().held.clear();
    futures::future::join_all(many).await;
    assert!(net.tenants.shares().is_empty());
}

/// A lookup that panics is a failed lookup: no tenant, kept for a moment, and nothing of it stays
/// behind.
#[tokio::test(start_paused = true)]
async fn a_lookup_that_panics_is_a_failed_one() {
    let (core, net) = world();
    let (p, t) = (addr(1, 1), tenant());
    core.says(p, Says::Panics);
    for c in connect(&net, p, 20) {
        assert_eq!(c.await.unwrap(), None);
    }
    assert_eq!(net.tenant_of(p).await, None);
    assert_eq!(core.asked(p), 1, "the failure is kept a moment");
    assert!(net.tenants.shares().is_empty());
    assert_eq!(net.tenants.places.available_permits(), LOOKUPS);
    core.says(p, Says::Tenant(Some(t)));
    tokio::time::sleep(FAILED_TTL).await;
    assert_eq!(net.tenant_of(p).await, Some(t));
}

/// Lookups without an answer write one warning a second, with the number of those left out.
#[test]
fn the_warnings_have_a_rate() {
    let t = Tenants::new();
    let now = Instant::now();
    assert_eq!(t.warn_now(now), Some(0));
    assert_eq!(t.warn_now(now), None);
    assert_eq!(t.warn_now(now + WARN_EVERY / 2), None);
    assert_eq!(t.warn_now(now + WARN_EVERY), Some(2));
    assert_eq!(t.warn_now(now + WARN_EVERY * 2), Some(0));
}

/// Many new addresses at once: every one gets its answer in its turn, and the core never gets
/// more lookups at a time than it takes.
#[tokio::test(start_paused = true)]
async fn many_new_addresses_wait_for_their_turn() {
    let (core, net) = world();
    let mut all = Vec::new();
    for space in 0..10 {
        let t = tenant();
        for n in 0..10 {
            core.says(addr(space, n), Says::Tenant(Some(t)));
            all.push((t, connect(&net, addr(space, n), 5)));
        }
    }
    for (t, conns) in all {
        for c in conns {
            assert_eq!(c.await.unwrap(), Some(t));
        }
    }
    assert_eq!(core.state().most, LOOKUPS_NEW);
}

/// A failure never shortens a good answer, and a good answer never outlives its time because the
/// lookup after it fails. A failure is kept for a short time only.
#[tokio::test(start_paused = true)]
async fn a_failed_lookup_neither_replaces_nor_prolongs_an_answer() {
    let (core, net) = world();
    let (p, t) = (addr(1, 1), tenant());
    core.says(p, Says::Tenant(Some(t)));
    let start = Instant::now();
    assert_eq!(net.tenant_of(p).await, Some(t));
    core.says(p, Says::Fails);
    while start.elapsed() + Duration::from_millis(50) < TENANT_TTL {
        assert_eq!(net.tenant_of(p).await, Some(t), "{:?}", start.elapsed());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep_until(start + TENANT_TTL).await;
    for c in connect(&net, p, 20) {
        assert_eq!(c.await.unwrap(), None, "the old answer is over");
    }
    assert_eq!(core.asked(p), 2);
    core.says(p, Says::Tenant(Some(t)));
    assert_eq!(net.tenant_of(p).await, None, "the failure is kept a moment");
    tokio::time::sleep(FAILED_TTL).await;
    assert_eq!(net.tenant_of(p).await, Some(t));
}

/// An address that another tenant has now, or nobody, is not answered from the old answer, also
/// when the lookup fails, and also when the old answer came late.
#[tokio::test(start_paused = true)]
async fn an_address_that_changed_hands_is_asked_again() {
    let (core, net) = world();
    let (p, a, b) = (addr(1, 1), tenant(), tenant());
    core.says(p, Says::Tenant(Some(a)));
    let start = Instant::now();
    assert_eq!(net.tenant_of(p).await, Some(a));
    core.says(p, Says::Tenant(Some(b)));
    tokio::time::sleep_until(start + TENANT_TTL).await;
    assert_eq!(net.tenant_of(p).await, Some(b), "the new owner");
    core.says(p, Says::Tenant(None));
    tokio::time::sleep(TENANT_TTL).await;
    assert_eq!(net.tenant_of(p).await, None, "no owner");
    core.says(p, Says::Tenant(Some(a)));
    tokio::time::sleep(TENANT_TTL).await;
    assert_eq!(net.tenant_of(p).await, Some(a));
    core.says(p, Says::Fails);
    tokio::time::sleep(TENANT_TTL).await;
    assert_eq!(net.tenant_of(p).await, None, "the lookup failed");

    // A lookup that takes longer than an answer may live: a connection that comes after that
    // time does not take its answer, and the answer is not kept.
    core.says(p, Says::Tenant(Some(a)));
    tokio::time::sleep(TENANT_TTL).await;
    core.state().held.insert(p);
    let before = core.asked(p);
    let first = connect(&net, p, 1).remove(0);
    tokio::time::sleep(TENANT_TTL).await;
    assert_eq!(
        net.tenant_of(p).await,
        None,
        "the lookup is too old to join"
    );
    assert_eq!(core.asked(p), before + 1, "still one lookup at a time");
    core.state().held.clear();
    assert_eq!(first.await.unwrap(), Some(a));
    core.says(p, Says::Tenant(Some(b)));
    assert_eq!(net.tenant_of(p).await, Some(b));
}

/// A full map drops what is over first, and never a lookup that runs.
#[tokio::test(start_paused = true)]
async fn a_full_map_makes_room() {
    let now = Instant::now();
    let (_tx, rx) = watch::channel(None);
    let known = |until: Instant| Known {
        answer: Some((None, until)),
        ..Known::default()
    };
    let fill = |fresh: u8| {
        let mut m = HashMap::new();
        for n in 0..10 {
            let until = if n < fresh { now + TENANT_TTL } else { now };
            m.insert(addr(1, n), known(until));
        }
        m.get_mut(&addr(1, 9)).unwrap().lookup = Some(Lookup {
            started: now,
            answer: rx.clone(),
        });
        m
    };
    let mut m = fill(3);
    Tenants::make_room(&mut m, 11, now);
    assert_eq!(m.len(), 10, "not full");
    Tenants::make_room(&mut m, 10, now);
    assert_eq!(m.len(), 4, "the fresh ones and the running one stay");
    let mut m = fill(9);
    Tenants::make_room(&mut m, 10, now);
    assert_eq!(m.len(), 1, "nearly all fresh: only the running one stays");
}
