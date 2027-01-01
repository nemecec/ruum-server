//! The proxy listener: `CONNECT host:port` only, the checks in order, the connect to the checked
//! address, the relay with its limits, the byte counters and one log line per request.
//!
//! Every connection pays a token of its identity's connection rate at accept, before its head is
//! read ([`admit`]); connections from unknown sources share one bucket ([`UNKNOWN_RATE`]). A
//! connection over the rate gets a fixed answer written without waiting and is closed in the
//! accept loop: no task, no head read, and one log line per
//! [`crate::limits::RATE_REPORT_INTERVAL`] with the number of such refusals instead of one line
//! each. So a flood of refused requests costs the proxy, its log and the usage counters no more
//! than the rate allows.
//!
//! A pod's address can be another pod's by now (backlog I6-17). So a connection from an address
//! with a credential pays and waits at the address's own [`Door`](crate::limits::Door), as nobody,
//! until its head has shown the credential; only then it pays the identity's rate and takes the
//! slots of the identity and its tenant ([`Admission::Unproven`]).

use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};

use crate::addr::{BadHost, Host, canonical, parse_host};
use crate::api::{DENY_HEADER, DenyReason, WorkloadIdentity};
use crate::credential::proxy_credential_ok;
use crate::limits::{ConnectionPermit, DoorPermit, LimitConfig, LimitState, TenantPermit};
use crate::policy::{Decision, EgressPolicy, Identified};
use crate::resolver::Resolver;
use crate::usage::Usage;

/// The largest request head the proxy reads.
pub const MAX_HEAD: usize = 8 * 1024;

/// Client connections at once from sources in no registered network (all of them together). In
/// normal operation there are none; the cap keeps them from taking the global connection cap.
pub const MAX_UNKNOWN_CONNECTIONS: usize = 64;

/// The connection rate of all sources in no registered network together: 600 a minute, 128 at
/// once. In normal operation there are none; the bucket keeps a flood from them from costing the
/// proxy and its log more than that.
pub const UNKNOWN_RATE: LimitConfig = LimitConfig {
    max_tunnels: 0,
    per_minute: 600,
    burst: 128,
    idle_timeout: Duration::from_secs(1),
    max_lifetime: Duration::from_secs(1),
};

/// Everything a request needs.
pub struct ProxyState {
    pub policy: Arc<dyn EgressPolicy>,
    pub resolver: Arc<dyn Resolver>,
    pub usage: Arc<Usage>,
    pub log: Arc<dyn LogSink>,
    /// Resolving plus connecting to the upstream.
    pub connect_timeout: Duration,
    /// The request head must arrive within this time.
    pub head_timeout: Duration,
    /// The slots of [`MAX_UNKNOWN_CONNECTIONS`] (see [`ProxyState::unknown_slots`]).
    pub unknown: Arc<Semaphore>,
    /// The token bucket of [`UNKNOWN_RATE`] (see [`ProxyState::unknown_rate`]).
    pub unknown_rate: Arc<LimitState>,
    /// Name lookups at once, all tenants together ([`crate::limits::MAX_LOOKUPS`]).
    pub lookups: Arc<Semaphore>,
    pub stop: Arc<Stopping>,
}

/// How far the proxy's stop is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Phase {
    Serving,
    /// No new connection; the open tunnels go on.
    Draining,
    /// The tunnels that are still open end now.
    Cut,
}

/// The stop of the proxy: [`Stopping::stop`] once, then [`serve`] ends by itself.
pub struct Stopping {
    phase: watch::Sender<Phase>,
    /// How long the open tunnels may go on.
    drain: Duration,
}

/// The open tunnels get this long after the stop signal.
pub const TUNNEL_DRAIN: Duration = Duration::from_secs(15);
/// What a connection gets after [`TUNNEL_DRAIN`] to close and write its log line.
pub const CLOSE_LIMIT: Duration = Duration::from_secs(1);

impl Default for Stopping {
    fn default() -> Self {
        Stopping::with_drain(TUNNEL_DRAIN)
    }
}

impl Stopping {
    pub fn with_drain(drain: Duration) -> Stopping {
        Stopping {
            phase: watch::Sender::new(Phase::Serving),
            drain,
        }
    }

    /// Ends the accept loop; the open tunnels get their time.
    pub fn stop(&self) {
        self.reach(Phase::Draining);
    }

    pub fn is_stopping(&self) -> bool {
        *self.phase.borrow() >= Phase::Draining
    }

    fn reach(&self, phase: Phase) {
        self.phase.send_modify(|p| *p = phase.max(*p));
    }

    fn at(&self, phase: Phase) -> impl Future<Output = ()> + Send + use<> {
        let mut seen = self.phase.subscribe();
        async move {
            if seen.wait_for(|p| *p >= phase).await.is_err() {
                // The proxy is gone, and with it everything that could wait.
                std::future::pending::<()>().await;
            }
        }
    }
}

impl ProxyState {
    /// The slots for connections from unknown sources.
    pub fn unknown_slots() -> Arc<Semaphore> {
        Arc::new(Semaphore::new(MAX_UNKNOWN_CONNECTIONS))
    }

    /// The connection rate of unknown sources.
    pub fn unknown_rate() -> Arc<LimitState> {
        LimitState::new(&UNKNOWN_RATE)
    }
}

/// One line per request. It holds no path, query string, header or body.
#[derive(Clone, Debug)]
pub struct TunnelLog {
    pub source: IpAddr,
    pub network: Option<Arc<str>>,
    pub identity: Option<WorkloadIdentity>,
    /// The checked host name or IP literal; `-` when the request named none (or not validly).
    pub host: String,
    /// `0` when the request named none.
    pub port: u16,
    pub resolved: Option<SocketAddr>,
    pub status: u16,
    pub deny: Option<DenyReason>,
    pub bytes_up: u64,
    pub bytes_down: u64,
    pub duration: Duration,
    /// For connections refused over the rate: how many this line stands for (the refusals since
    /// the last such line of the identity). `None` on the line of one request.
    pub refused: Option<u64>,
}

impl fmt::Display for TunnelLog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "egress source={}", self.source)?;
        match (&self.network, &self.identity) {
            (Some(n), Some(i)) => write!(
                f,
                " network={n} tenant={} app={} deployment={} environment={}",
                i.tenant,
                i.app,
                i.deployment,
                i.environment.as_str()
            )?,
            _ => f.write_str(" network=-")?,
        }
        write!(f, " host={} port={}", self.host, self.port)?;
        match self.resolved {
            Some(a) => write!(f, " resolved={a}")?,
            None => f.write_str(" resolved=-")?,
        }
        write!(f, " status={}", self.status)?;
        if let Some(d) = self.deny {
            write!(f, " deny={}", d.as_str())?;
        }
        write!(
            f,
            " bytes_up={} bytes_down={} duration_ms={}",
            self.bytes_up,
            self.bytes_down,
            self.duration.as_millis()
        )?;
        if let Some(n) = self.refused {
            write!(f, " refused={n}")?;
        }
        Ok(())
    }
}

pub trait LogSink: Send + Sync {
    fn tunnel(&self, rec: &TunnelLog);
}

/// The log of the binary: `tracing` at `info`, target `ruum_egress::tunnel`.
pub struct TracingLog;

impl LogSink for TracingLog {
    fn tunnel(&self, rec: &TunnelLog) {
        tracing::info!(target: "ruum_egress::tunnel", "{rec}");
    }
}

/// A log kept in memory (tests). It also writes to `tracing`.
#[derive(Default)]
pub struct MemoryLog {
    lines: std::sync::Mutex<Vec<String>>,
}

impl MemoryLog {
    pub fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl LogSink for MemoryLog {
    fn tunnel(&self, rec: &TunnelLog) {
        TracingLog.tunnel(rec);
        self.lines
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(rec.to_string());
    }
}

/// Accepts connections until the proxy stops ([`Stopping`]). Then no new one is taken, and the
/// open ones may go on for the stop's time; what is still open is closed, its bytes counted. At most `max_connections` at once over all
/// sources; a connection above it is closed at once. Each accepted connection is admitted
/// (identified by its source and counted against its identity's connection cap, see [`admit`])
/// in this loop, before its request head is read.
pub async fn serve(listener: TcpListener, state: Arc<ProxyState>, max_connections: usize) {
    let slots = Arc::new(Semaphore::new(max_connections));
    let stopping = state.stop.at(Phase::Draining);
    tokio::pin!(stopping);
    loop {
        let accepted = tokio::select! {
            biased;
            () = &mut stopping => break,
            a = listener.accept() => a,
        };
        let (stream, peer) = match accepted {
            Ok(x) => x,
            Err(e) => {
                tracing::warn!("egress accept failed: {e}");
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            drop(stream);
            continue;
        };
        let admission = match admit(&state, peer) {
            Admission::OverRate {
                who,
                reason,
                report,
            } => {
                // Refused in this loop: the fixed answer if the socket takes it now, then
                // closed. No task and no read.
                let answer = over_rate(&state, peer, who, reason, report);
                let _ = stream.try_write(answer);
                drop(stream);
                drop(slot);
                continue;
            }
            a => a,
        };
        let _ = stream.set_nodelay(true);
        let state = state.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = run(&state, peer, admission, stream) => {}
                // A tunnel ends by itself at the cut; a request without one just goes.
                () = async {
                    state.stop.at(Phase::Cut).await;
                    tokio::time::sleep(CLOSE_LIMIT / 2).await;
                } => {}
            }
            drop(slot);
        });
    }
    drop(listener);
    let open = || max_connections - slots.available_permits();
    let ended = async || {
        while open() > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tracing::info!(
        open = open(),
        "ruum-egress stops: it takes no new connection"
    );
    if tokio::time::timeout(state.stop.drain, ended())
        .await
        .is_err()
    {
        tracing::info!(
            open = open(),
            "ruum-egress closes the tunnels that are still open"
        );
    }
    state.stop.reach(Phase::Cut);
    let _ = tokio::time::timeout(CLOSE_LIMIT, ended()).await;
}

struct Ctx {
    start: Instant,
    source: IpAddr,
    who: Option<Identified>,
    host: String,
    port: u16,
    resolved: Option<SocketAddr>,
}

impl Ctx {
    fn record(&self, status: u16, deny: Option<DenyReason>, up: u64, down: u64) -> TunnelLog {
        TunnelLog {
            source: self.source,
            network: self.who.as_ref().map(|w| w.network.clone()),
            identity: self.who.as_ref().map(|w| w.identity),
            host: self.host.clone(),
            port: self.port,
            resolved: self.resolved,
            status,
            deny,
            bytes_up: up,
            bytes_down: down,
            duration: self.start.elapsed(),
            refused: None,
        }
    }
}

async fn deny<S: AsyncWrite + Unpin>(state: &ProxyState, ctx: &Ctx, client: &mut S, r: DenyReason) {
    let status = r.status();
    let (text, more) = match status {
        405 => ("Method Not Allowed", ""),
        407 => (
            "Proxy Authentication Required",
            "Proxy-Authenticate: Basic realm=\"ruum-egress\"\r\n",
        ),
        _ => ("Forbidden", ""),
    };
    let answer = format!(
        "HTTP/1.1 {status} {text}\r\n{DENY_HEADER}: {}\r\n{more}Content-Length: 0\r\nConnection: close\r\n\r\n",
        r.as_str()
    );
    let _ = client.write_all(answer.as_bytes()).await;
    let _ = client.shutdown().await;
    if let Some(w) = &ctx.who
        && r != DenyReason::UnknownSource
    {
        state.usage.add_denied(&w.identity);
    }
    state.log.tunnel(&ctx.record(status, Some(r), 0, 0));
}

async fn plain<S: AsyncWrite + Unpin>(state: &ProxyState, ctx: &Ctx, client: &mut S, status: u16) {
    let text = match status {
        400 => "Bad Request",
        502 => "Bad Gateway",
        _ => "Error",
    };
    let answer =
        format!("HTTP/1.1 {status} {text}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    let _ = client.write_all(answer.as_bytes()).await;
    let _ = client.shutdown().await;
    state.log.tunnel(&ctx.record(status, None, 0, 0));
}

/// The fixed answers to a connection over the rate.
static OVER_RATE_LIMIT: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| fixed_deny(DenyReason::Limit));
static OVER_RATE_UNKNOWN: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| fixed_deny(DenyReason::UnknownSource));

fn fixed_deny(r: DenyReason) -> String {
    format!(
        "HTTP/1.1 {} Forbidden\r\n{DENY_HEADER}: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        r.status(),
        r.as_str()
    )
}

/// A connection over the rate: counts it (each one at once, so a flood that stops leaves no
/// refusal uncounted: backlog S-69), writes the sampled log line when `report` says so, and
/// returns the fixed answer. Nothing here waits.
fn over_rate(
    state: &ProxyState,
    peer: SocketAddr,
    who: Option<Identified>,
    reason: DenyReason,
    report: Option<u64>,
) -> &'static [u8] {
    if let Some(w) = &who {
        state.usage.add_denied(&w.identity);
    }
    if let Some(n) = report {
        let ctx = Ctx {
            start: Instant::now(),
            source: canonical(peer.ip()),
            who,
            host: "-".to_string(),
            port: 0,
            resolved: None,
        };
        let mut rec = ctx.record(reason.status(), Some(reason), 0, 0);
        rec.refused = Some(n);
        state.log.tunnel(&rec);
    }
    match reason {
        DenyReason::Limit => OVER_RATE_LIMIT.as_bytes(),
        _ => OVER_RATE_UNKNOWN.as_bytes(),
    }
}

/// Reads the request head (to the empty line). Returns the head and the bytes after it, or
/// `None` when the client closes, is too slow or sends more than [`MAX_HEAD`].
async fn read_head<S: AsyncRead + Unpin>(
    client: &mut S,
    timeout: Duration,
) -> Option<(Vec<u8>, Vec<u8>)> {
    let read = async {
        let mut buf = Vec::with_capacity(1024);
        let mut tmp = [0u8; 2048];
        loop {
            let n = client.read(&mut tmp).await.ok()?;
            if n == 0 {
                return None;
            }
            let from = buf.len().saturating_sub(3);
            buf.extend_from_slice(&tmp[..n]);
            if let Some(p) = buf[from..].windows(4).position(|w| w == b"\r\n\r\n") {
                let end = from + p + 4;
                if end > MAX_HEAD {
                    return None;
                }
                let rest = buf.split_off(end);
                return Some((buf, rest));
            }
            if buf.len() > MAX_HEAD {
                return None;
            }
        }
    };
    tokio::time::timeout(timeout, read).await.ok().flatten()
}

/// What [`admit`] decided for one connection, before its request head is read.
pub enum Admission {
    /// The connection holds a slot: its identity's connection slot, or one of the unknown
    /// sources' slots (`who` is `None`).
    Admitted { who: Option<Identified>, slot: Slot },
    /// The address is registered for `claimed`, whose credential the head must show first. Until
    /// then the connection is nobody's: it holds a place at the address's door only.
    Unproven {
        claimed: Identified,
        slot: DoorPermit,
    },
    /// No slot was free: the identity holds `max_tunnels + PENDING_ALLOWANCE` connections, its
    /// tenant holds its share ([`crate::limits::TenantLimits`]), the address's door is full, or the unknown sources hold [`MAX_UNKNOWN_CONNECTIONS`]. The connection is refused at once,
    /// without waiting for its head.
    Full {
        who: Option<Identified>,
        reason: DenyReason,
    },
    /// The connection rate is used up (the identity's bucket, the door's, or [`UNKNOWN_RATE`]): refused
    /// at once with a fixed answer. `report` is the number of such refusals to log now, at most
    /// once per [`crate::limits::RATE_REPORT_INTERVAL`]
    /// ([`LimitState::take_connection_token`]).
    OverRate {
        who: Option<Identified>,
        reason: DenyReason,
        report: Option<u64>,
    },
}

/// The slot an admitted connection holds until it closes.
pub enum Slot {
    Identity(ConnectionPermit, TenantPermit),
    Unknown(OwnedSemaphorePermit),
}

/// Identifies a new connection by its source address (only the network it came from), takes a
/// token of its connection rate and a connection slot for it. Called right after accept and
/// before anything is read, so a connection that sends nothing, or a request that will be
/// refused, counts against its own identity, never against other apps. An address with a
/// credential names nobody yet: such a connection counts at the address's door.
pub fn admit(state: &ProxyState, peer: SocketAddr) -> Admission {
    let Some(who) = state.policy.identify(canonical(peer.ip())) else {
        let reason = DenyReason::UnknownSource;
        if let Err(report) = state.unknown_rate.take_connection_token(&UNKNOWN_RATE) {
            return Admission::OverRate {
                who: None,
                reason,
                report,
            };
        }
        return match state.unknown.clone().try_acquire_owned() {
            Ok(p) => Admission::Admitted {
                who: None,
                slot: Slot::Unknown(p),
            },
            Err(_) => Admission::Full { who: None, reason },
        };
    };
    let Some(door) = &who.door else {
        return admit_identity(who);
    };
    // The refusals here name and charge nobody.
    let reason = DenyReason::Limit;
    if let Err(report) = door.take_connection_token(&who.limits) {
        return Admission::OverRate {
            who: None,
            reason,
            report,
        };
    }
    match door.try_enter(&who.tenant) {
        Some(slot) => Admission::Unproven { claimed: who, slot },
        None => Admission::Full { who: None, reason },
    }
}

/// Takes a token of the identity's rate and a connection of the identity and its tenant, for a
/// connection that is `who`'s: by its network alone, or because it has shown the credential.
fn admit_identity(who: Identified) -> Admission {
    let reason = DenyReason::Limit;
    if let Err(report) = who.limit_state.take_connection_token(&who.limits) {
        return Admission::OverRate {
            who: Some(who),
            reason,
            report,
        };
    }
    let own = who.limit_state.try_open_connection(&who.limits);
    match own.and_then(|p| Some((p, who.tenant.try_open_connection()?))) {
        Some((p, t)) => Admission::Admitted {
            who: Some(who),
            slot: Slot::Identity(p, t),
        },
        None => Admission::Full {
            who: Some(who),
            reason,
        },
    }
}

/// Handles one client connection from `peer`: [`admit`], then [`run`].
pub async fn handle<S>(state: &ProxyState, peer: SocketAddr, client: S)
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let admission = admit(state, peer);
    run(state, peer, admission, client).await;
}

/// Handles one admitted (or refused) client connection from `peer`.
pub async fn run<S>(state: &ProxyState, peer: SocketAddr, admission: Admission, mut client: S)
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let mut ctx = Ctx {
        start: Instant::now(),
        source: canonical(peer.ip()),
        who: None,
        host: "-".to_string(),
        port: 0,
        resolved: None,
    };
    // The door first, when the address needs a credential: the head must show it.
    let (admission, read) = match admission {
        Admission::Unproven { claimed, slot } => {
            let Some(read) = read_head(&mut client, state.head_timeout).await else {
                return;
            };
            // Another pod may have the address by now (I6-17). The credential can only refuse,
            // never name another app. A request without it is nobody's, so neither the log nor
            // the counters name the app.
            let head_text = String::from_utf8_lossy(&read.0);
            let shown = claimed.credential.as_ref();
            if !shown.is_some_and(|want| proxy_credential_ok(&head_text, want)) {
                return deny(state, &ctx, &mut client, DenyReason::Credential).await;
            }
            // From here on the connection is the identity's and pays as every other one.
            let admission = admit_identity(claimed);
            drop(slot);
            (admission, Some(read))
        }
        a => (a, None),
    };
    let _slot = match admission {
        Admission::Admitted { who, slot } => {
            ctx.who = who;
            slot
        }
        // Not reached: `admit_identity` never answers it.
        Admission::Unproven { .. } => return,
        Admission::Full { who, reason } => {
            // Answered at once (without a door the head is not read) and closed.
            ctx.who = who;
            return deny(state, &ctx, &mut client, reason).await;
        }
        Admission::OverRate {
            who,
            reason,
            report,
        } => {
            let answer = over_rate(state, peer, who, reason, report);
            let _ = client.write_all(answer).await;
            let _ = client.shutdown().await;
            return;
        }
    };
    let read = match read {
        Some(r) => Some(r),
        None => read_head(&mut client, state.head_timeout).await,
    };
    let Some((head, rest)) = read else {
        return;
    };
    let head_text = String::from_utf8_lossy(&head);
    let request_line = head_text.lines().next().unwrap_or_default();
    let mut parts = request_line.split(' ');
    let method = parts.next().unwrap_or_default();
    let target = parts.next().unwrap_or_default();
    let version = parts.next().unwrap_or_default();

    // 1. Who: only the network the connection came from, decided at accept (`admit`), never
    // from anything in the head (a credential was checked above).
    let Some(who) = ctx.who.clone() else {
        return deny(state, &ctx, &mut client, DenyReason::UnknownSource).await;
    };

    // 2. CONNECT only: the proxy never sees a path or a query string.
    if method != "CONNECT" {
        ctx.host = "-".to_string();
        return deny(state, &ctx, &mut client, DenyReason::Method).await;
    }
    if !version.starts_with("HTTP/1.") || parts.next().is_some() {
        return plain(state, &ctx, &mut client, 400).await;
    }

    // 3. The target: host:port.
    let Some((raw_host, raw_port)) = target.rsplit_once(':') else {
        return plain(state, &ctx, &mut client, 400).await;
    };
    let port = match raw_port.parse::<u16>() {
        Ok(p) if p != 0 && raw_port.bytes().all(|b| b.is_ascii_digit()) => p,
        _ => return plain(state, &ctx, &mut client, 400).await,
    };
    ctx.port = port;
    let host = match parse_host(raw_host) {
        Ok(h) => h,
        Err(BadHost::BadNumber) => {
            return deny(state, &ctx, &mut client, DenyReason::Address).await;
        }
        Err(BadHost::Malformed) => return plain(state, &ctx, &mut client, 400).await,
    };
    ctx.host = host.to_string();

    // 4. The port and the allow-list, before any DNS query.
    if let Err(r) = state.policy.precheck(&who, &host, port) {
        return deny(state, &ctx, &mut client, r).await;
    }

    // 5. The tunnels of the identity at once (the connection paid its rate token at accept).
    let Some(permit) = who.limit_state.try_acquire(&who.limits) else {
        return deny(state, &ctx, &mut client, DenyReason::Limit).await;
    };

    // 6. Resolve once, check every answer, connect to the checked address.
    let deadline = tokio::time::Instant::now() + state.connect_timeout;
    let resolved = match &host {
        Host::Ip(ip) => vec![*ip],
        Host::Name(name) => {
            // The permit goes with the lookup, not with this request (RUNTIME-6).
            let Some(lookup) = who.tenant.try_lookup(&state.lookups) else {
                return deny(state, &ctx, &mut client, DenyReason::Limit).await;
            };
            match tokio::time::timeout_at(deadline, state.resolver.resolve(name, lookup)).await {
                Ok(Ok(a)) if !a.is_empty() => a,
                _ => return plain(state, &ctx, &mut client, 502).await,
            }
        }
    };
    let checked = match state.policy.decide(&who, &host, port, &resolved) {
        Decision::Allow(ip) => ip,
        Decision::Deny(r) => return deny(state, &ctx, &mut client, r).await,
    };
    // Every answer passed the address rules (one refused answer refuses them all), so each is a
    // checked address: try them in order, the one `decide` named first (an IPv6 answer first
    // fails at once on a network without IPv6). No new resolution.
    let mut candidates = vec![checked];
    for ip in &resolved {
        let ip = canonical(*ip);
        if !candidates.contains(&ip) {
            candidates.push(ip);
        }
    }
    let mut connected = None;
    for checked in candidates {
        let target = SocketAddr::new(checked, port);
        ctx.resolved = Some(target);
        match tokio::time::timeout_at(deadline, TcpStream::connect(target)).await {
            Ok(Ok(s)) => {
                connected = Some(s);
                break;
            }
            Ok(Err(_)) => continue,
            Err(_) => break,
        }
    }
    let Some(mut upstream) = connected else {
        return plain(state, &ctx, &mut client, 502).await;
    };
    let _ = upstream.set_nodelay(true);
    if client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await
        .is_err()
    {
        state.log.tunnel(&ctx.record(200, None, 0, 0));
        return;
    }
    state.usage.add_tunnel(&who.identity);

    // 7. Relay, counting bytes as they pass.
    let usage = state.usage.clone();
    let identity = who.identity;
    let mut early_up = 0u64;
    if !rest.is_empty() {
        usage.add_bytes(&identity, rest.len() as u64, 0);
        early_up = rest.len() as u64;
        if upstream.write_all(&rest).await.is_err() {
            state.log.tunnel(&ctx.record(200, None, early_up, 0));
            return;
        }
    }
    let gone = who.gone.clone();
    let cut = state.stop.at(Phase::Cut);
    let (up, down) = relay(
        client,
        upstream,
        who.limits.idle_timeout,
        who.limits.max_lifetime,
        async move {
            let unregistered = async {
                match gone {
                    // Nothing is ever sent: this ends when the registration does.
                    Some(mut g) => while g.changed().await.is_ok() {},
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                () = unregistered => {}
                () = cut => {}
            }
        },
        |n| usage.add_bytes(&identity, n, 0),
        |n| usage.add_bytes(&identity, 0, n),
    )
    .await;
    drop(permit);
    state
        .log
        .tunnel(&ctx.record(200, None, early_up + up, down));
}

/// Copies both ways until both sides close, an error, the idle timeout, the lifetime or the end
/// of `gone`. Returns the bytes up (client to upstream) and down.
pub async fn relay<C, U>(
    client: C,
    upstream: U,
    idle: Duration,
    lifetime: Duration,
    gone: impl Future<Output = ()>,
    on_up: impl Fn(u64),
    on_down: impl Fn(u64),
) -> (u64, u64)
where
    C: AsyncRead + AsyncWrite + Unpin,
    U: AsyncRead + AsyncWrite + Unpin,
{
    let start = tokio::time::Instant::now();
    let last = AtomicU64::new(0);
    let up = AtomicU64::new(0);
    let down = AtomicU64::new(0);
    let (mut cr, mut cw) = tokio::io::split(client);
    let (mut ur, mut uw) = tokio::io::split(upstream);

    let touch = || {
        last.store(start.elapsed().as_millis() as u64, Ordering::Relaxed);
    };
    let pumps = async {
        let a = pump(&mut cr, &mut uw, &up, &on_up, &touch);
        let b = pump(&mut ur, &mut cw, &down, &on_down, &touch);
        let _ = tokio::try_join!(a, b);
    };
    let watchdog = async {
        loop {
            let seen = Duration::from_millis(last.load(Ordering::Relaxed));
            let due = start + seen + idle;
            if tokio::time::Instant::now() >= due {
                return;
            }
            tokio::time::sleep_until(due).await;
        }
    };
    tokio::select! {
        _ = pumps => {}
        _ = watchdog => {}
        _ = gone => {}
        _ = tokio::time::sleep_until(start + lifetime) => {}
    }
    let _ = cw.shutdown().await;
    let _ = uw.shutdown().await;
    (up.load(Ordering::Relaxed), down.load(Ordering::Relaxed))
}

async fn pump<R, W>(
    r: &mut R,
    w: &mut W,
    count: &AtomicU64,
    on_bytes: &impl Fn(u64),
    touch: &impl Fn(),
) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        let n = r.read(&mut buf).await?;
        if n == 0 {
            // Half close: the other direction goes on until it ends too.
            let _ = w.shutdown().await;
            return Ok(());
        }
        touch();
        count.fetch_add(n as u64, Ordering::Relaxed);
        on_bytes(n as u64);
        w.write_all(&buf[..n]).await?;
        touch();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::addr::DenyList;
    use crate::api::{Environment, NetworkRegistration};
    use crate::limits::{LookupPermit, TenantLimits};
    use crate::policy::MemoryPolicy;
    use std::sync::Mutex;
    use uuid::Uuid;

    /// A name server that never answers: each lookup keeps its permit, as the thread of a
    /// blocked `getaddrinfo` does, after the request gave up.
    #[derive(Default)]
    struct Stuck(Mutex<Vec<LookupPermit>>);

    #[async_trait::async_trait]
    impl Resolver for Stuck {
        async fn resolve(&self, _: &str, permit: LookupPermit) -> io::Result<Vec<IpAddr>> {
            self.0.lock().unwrap().push(permit);
            std::future::pending().await
        }
    }

    /// RUNTIME-6: the lookups that one tenant leaves behind are bounded, whichever of its apps
    /// asks, and the other tenants still get theirs.
    #[tokio::test]
    async fn stuck_lookups_of_one_tenant_are_bounded() {
        let share = TenantLimits {
            connections: 100,
            lookups: 3,
        };
        let policy = MemoryPolicy::new(DenyList::default(), vec![443], LimitConfig::default(), 16)
            .with_tenant_limits(share);
        let policy = Arc::new(policy);
        let (t1, t2) = (Uuid::now_v7(), Uuid::now_v7());
        let register = |i: usize, tenant: Uuid| {
            let reg = NetworkRegistration {
                subnet: format!("10.0.0.{i}/32"),
                identity: WorkloadIdentity {
                    tenant,
                    app: Uuid::now_v7(),
                    deployment: Uuid::now_v7(),
                    environment: Environment::Live,
                },
                allow: None,
                limits: None,
                credential_sha256: None,
                lease_secs: None,
            };
            policy.register(&format!("n{i}"), &reg).unwrap();
        };
        for (i, tenant) in [t1, t1, t2].into_iter().enumerate() {
            register(i, tenant);
        }
        let resolver = Arc::new(Stuck::default());
        let state = Arc::new(ProxyState {
            policy: policy.clone(),
            resolver: resolver.clone(),
            usage: Arc::new(Usage::new()),
            log: Arc::new(MemoryLog::default()),
            connect_timeout: Duration::from_millis(50),
            head_timeout: Duration::from_secs(5),
            unknown: ProxyState::unknown_slots(),
            unknown_rate: ProxyState::unknown_rate(),
            lookups: Arc::new(Semaphore::new(16)),
            stop: Arc::default(),
        });
        let ask = |app: u8| {
            let state = state.clone();
            async move {
                let (mut client, server) = tokio::io::duplex(4096);
                let peer = SocketAddr::from(([10, 0, 0, app], 40000));
                let head = b"CONNECT slow.example.net:443 HTTP/1.1\r\n\r\n";
                client.write_all(head).await.unwrap();
                handle(&state, peer, server).await;
                let mut answer = String::new();
                client.read_to_string(&mut answer).await.unwrap();
                answer
            }
        };
        for app in [0, 1, 0] {
            let a = ask(app).await;
            assert!(a.starts_with("HTTP/1.1 502 "), "app {app}: {a}");
        }
        for app in [0, 1] {
            let a = ask(app).await;
            assert!(a.contains("X-Ruum-Egress-Deny: limit"), "app {app}: {a}");
        }
        assert!(ask(2).await.starts_with("HTTP/1.1 502 "), "another tenant");
        assert_eq!(resolver.0.lock().unwrap().len(), 4);
        // Leaving and coming back gives no new share (Kimi review of EGRESS-1, finding 4).
        for i in [0, 1] {
            policy.unregister(&format!("n{i}"), None).unwrap();
        }
        policy.purge();
        register(0, t1);
        register(1, t1);
        let a = ask(0).await;
        assert!(
            a.contains("X-Ruum-Egress-Deny: limit"),
            "registered again: {a}"
        );
        // The threads come back, and so does the share.
        resolver.0.lock().unwrap().clear();
        assert!(ask(1).await.starts_with("HTTP/1.1 502 "));
    }

    /// The memory policy, with loopback as an allowed destination.
    struct OpenPolicy(MemoryPolicy);

    impl EgressPolicy for OpenPolicy {
        fn identify(&self, source: IpAddr) -> Option<Identified> {
            self.0.identify(source)
        }
        fn precheck(&self, _: &Identified, _: &Host, _: u16) -> Result<(), DenyReason> {
            Ok(())
        }
        fn decide(&self, _: &Identified, _: &Host, _: u16, resolved: &[IpAddr]) -> Decision {
            Decision::Allow(resolved[0])
        }
        fn register(
            &self,
            id: &str,
            reg: &NetworkRegistration,
        ) -> Result<(), crate::policy::RegisterError> {
            self.0.register(id, reg)
        }
        fn unregister(
            &self,
            id: &str,
            tenant: Option<Uuid>,
        ) -> Result<(), crate::policy::RegisterError> {
            self.0.unregister(id, tenant)
        }
        fn registered(&self) -> usize {
            self.0.registered()
        }
    }

    /// A proxy that stops: the accept loop ends at once, an open tunnel goes on for its time and
    /// is then closed, with every byte counted.
    #[tokio::test]
    async fn an_open_tunnel_is_closed_at_the_limit_of_the_stop() {
        let echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let to = echo.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut s, _) = echo.accept().await.unwrap();
            let (mut r, mut w) = s.split();
            let _ = tokio::io::copy(&mut r, &mut w).await;
        });
        let stop = Arc::new(Stopping::with_drain(Duration::from_millis(800)));
        let id = WorkloadIdentity {
            tenant: Uuid::now_v7(),
            app: Uuid::now_v7(),
            deployment: Uuid::now_v7(),
            environment: Environment::Live,
        };
        let policy = MemoryPolicy::new(
            DenyList::default(),
            vec![to.port()],
            LimitConfig::default(),
            16,
        );
        let reg = NetworkRegistration {
            subnet: "127.0.0.1/32".into(),
            identity: id,
            allow: None,
            limits: None,
            credential_sha256: None,
            lease_secs: None,
        };
        policy.register("a", &reg).unwrap();
        let log = Arc::new(MemoryLog::default());
        let state = Arc::new(ProxyState {
            policy: Arc::new(OpenPolicy(policy)),
            resolver: Arc::new(Stuck::default()),
            usage: Arc::new(Usage::new()),
            log: log.clone(),
            connect_timeout: Duration::from_secs(5),
            head_timeout: Duration::from_secs(5),
            unknown: ProxyState::unknown_slots(),
            unknown_rate: ProxyState::unknown_rate(),
            lookups: Arc::new(Semaphore::new(1)),
            stop: stop.clone(),
        });
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = l.local_addr().unwrap();
        let serving = tokio::spawn(serve(l, state.clone(), 8));
        let mut c = TcpStream::connect(proxy).await.unwrap();
        c.write_all(format!("CONNECT {to} HTTP/1.1\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let head = b"HTTP/1.1 200 Connection Established\r\n\r\n";
        let mut got = vec![0u8; head.len()];
        // With a limit: a proxy that asks the resolver (stuck here) for an address never answers.
        tokio::time::timeout(Duration::from_secs(10), c.read_exact(&mut got))
            .await
            .expect("the tunnel opens without a second lookup")
            .unwrap();
        assert_eq!(got, head);

        let from = Instant::now();
        stop.stop();
        assert!(stop.is_stopping());
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(TcpStream::connect(proxy).await.is_err(), "a new connection");
        // The open tunnel still works.
        c.write_all(b"ping").await.unwrap();
        let mut pong = [0u8; 4];
        c.read_exact(&mut pong).await.unwrap();
        assert_eq!(&pong, b"ping");
        assert_eq!(c.read(&mut pong).await.unwrap_or(0), 0, "it is closed");
        serving.await.unwrap();
        let took = from.elapsed();
        assert!(
            took >= Duration::from_millis(800) && took < Duration::from_secs(3),
            "{took:?}"
        );
        let lines = log.lines();
        assert!(
            lines.len() == 1 && lines[0].contains("status=200 bytes_up=4 bytes_down=4"),
            "the tunnel has its log line: {lines:?}"
        );
        assert!(!state.usage.is_collected());
        let r = state.usage.drain();
        assert_eq!((r.entries[0].bytes_up, r.entries[0].bytes_down), (4, 4));
        assert!(state.usage.is_collected());
    }
}
