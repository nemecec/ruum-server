//! The wait before a Kubernetes sandbox takes its launch data (card SBX-3): the network policies
//! must hold for this pod before any code of the app runs.
//!
//! The node's policy agent learns a new pod shortly after its containers start. It refuses by
//! silence (it drops the packets), so an **answer** of a path that the policies refuse, a
//! connection or an error, says that they do not hold yet. Silence alone can be a lost packet or
//! a busy listener, so it counts only next to a path that the policies allow, and only over
//! [`ROUNDS`] rounds in a row (the same test as the build pods', `BUILD_SCRIPT` in
//! `src/builder/kube.rs`, in shorter rounds):
//!
//! - **Allowed**: the server's supervisor listener, where the launch data come from.
//! - **Refused**: this pod's node (its default route), at the kubelet's port and at a port without
//!   a listener, which the node's kernel answers at once; and the Kubernetes API.
//!
//! A round tries every path at once. It holds when the allowed path connects and no refused path
//! has answered [`QUIET`] after that. The time counts from the allowed connection, not from the
//! start of the round: a sandbox that gets little CPU sees every answer late, the allowed one
//! too. An answer that comes late counts against the rounds after it, and [`Held::confirm`] looks once
//! more after the launch request.
//!
//! The wait is before the launch request, so a pod whose policies never hold gets no secret and
//! no token, and the driver reports its end as the platform's, not as a crash of the app (the
//! run's seal names no launch of the pod).

use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

/// How many rounds in a row must hold.
pub const ROUNDS: u32 = 3;
/// How long every refused path must stay silent after the allowed one connected.
pub const QUIET: Duration = Duration::from_millis(100);
/// How long the allowed path may take to connect.
const ALLOWED_WITHIN: Duration = Duration::from_millis(500);
/// How long one try of a refused path listens for an answer: a whole round.
const REFUSED_TRY: Duration = Duration::from_millis(600);
/// How long a sandbox waits, then its start fails. Not longer than the driver's `start_period`
/// (10 s), so an app that starts late in the wait is not called unhealthy for it.
pub const BOUND: Duration = Duration::from_secs(10);
/// The pause after a round that did not hold: the first one, and the longest.
const PAUSE: (Duration, Duration) = (Duration::from_millis(50), Duration::from_millis(250));
/// The refused ports of the pod's node: the kubelet, and one without a listener.
const NODE_PORTS: [u16; 2] = [10250, 1];

/// What to wait for.
#[derive(Clone, Debug)]
pub struct Wait {
    /// The paths that the policies refuse.
    pub refused: Vec<SocketAddr>,
    pub bound: Duration,
}

impl Wait {
    /// The refused paths of the pod this process runs in.
    pub fn of_this_pod() -> Result<Self, String> {
        let routes = std::fs::read_to_string("/proc/net/route")
            .map_err(|e| format!("cannot read the pod's routes: {}", e.kind()))?;
        let node = default_gateway(&routes).ok_or("the pod has no default route")?;
        let var = |name: &str| std::env::var(name).unwrap_or_default();
        Ok(Self {
            refused: refused(
                node,
                &var("KUBERNETES_SERVICE_HOST"),
                &var("KUBERNETES_SERVICE_PORT"),
            ),
            bound: BOUND,
        })
    }
}

/// The refused paths. The app's manifest can set the two variables of the API, so the API is only
/// one more path: the node's two, which no setting of the app moves, are always tried.
fn refused(node: Ipv4Addr, api_host: &str, api_port: &str) -> Vec<SocketAddr> {
    let mut out: Vec<SocketAddr> = NODE_PORTS.map(|p| (node, p).into()).to_vec();
    if let (Ok(ip), Ok(port)) = (api_host.parse::<IpAddr>(), api_port.parse::<u16>()) {
        out.push((ip, port).into());
    }
    out
}

/// The gateway of the default route in the text of `/proc/net/route` (addresses as hex numbers in
/// the byte order of the machine, which is little-endian on every platform of ours).
fn default_gateway(routes: &str) -> Option<Ipv4Addr> {
    routes.lines().skip(1).find_map(|l| {
        let mut f = l.split_whitespace().skip(1);
        let (destination, gateway) = (f.next()?, f.next()?);
        let gateway = u32::from_str_radix(gateway, 16).ok()?;
        (destination == "00000000" && gateway != 0).then(|| Ipv4Addr::from(gateway.to_le_bytes()))
    })
}

/// The end of a wait whose policies hold.
#[derive(Debug)]
pub struct Held {
    pub after: Duration,
    /// Why the last round that did not hold did not, if there was one.
    pub before: Option<String>,
    /// The answers that refused paths still give to the tries of the last rounds.
    late: Receiver<SocketAddr>,
}

impl Held {
    /// The second look, after the launch request: when a refused path answered since the wait
    /// ended (its try listens for [`REFUSED_TRY`]), the wait begins again. The request takes time
    /// anyway, so a very slow answer still counts and a start gets no slower. When this second
    /// wait fails, the pod has taken its launch, so the driver counts the end as the app's.
    pub fn confirm(mut self, allowed: SocketAddr, wait: &Wait) -> Result<(), String> {
        while self.late.try_recv().is_ok() {
            self = hold(allowed, wait)?;
        }
        Ok(())
    }
}

/// One line for the pod's log. `deploy/staging/ops/netpol-isolation.sh` reads it.
impl std::fmt::Display for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let ms = self.after.as_millis();
        write!(f, "the network policies hold after {ms} ms")?;
        match &self.before {
            Some(why) => write!(f, " (before: {why})"),
            None => Ok(()),
        }
    }
}

/// Waits until [`ROUNDS`] rounds in a row held. `Err` says which path was wrong last when
/// `wait.bound` has passed.
pub fn hold(allowed: SocketAddr, wait: &Wait) -> Result<Held, String> {
    hold_with(allowed, wait, answered)
}

/// [`hold`] with `answers`: whether a refused path answers within [`REFUSED_TRY`].
fn hold_with(
    allowed: SocketAddr,
    wait: &Wait,
    answers: fn(SocketAddr) -> bool,
) -> Result<Held, String> {
    if wait.refused.is_empty() {
        return Err("no refused path to test the network policies with".to_owned());
    }
    let start = Instant::now();
    let end = start + wait.bound;
    let mut pause = PAUSE.0;
    let mut before = None;
    loop {
        let why = match rounds(allowed, &wait.refused, answers, end)? {
            Ok(late) => {
                return Ok(Held {
                    after: start.elapsed(),
                    before,
                    late,
                });
            }
            Err(Some(why)) => why,
            Err(None) => before
                .take()
                .unwrap_or_else(|| "no time for a round".to_owned()),
        };
        if Instant::now() + pause >= end {
            return Err(format!(
                "the network policies do not hold for this sandbox within {} ms ({why}); the app was not started",
                wait.bound.as_millis()
            ));
        }
        before = Some(why);
        std::thread::sleep(pause);
        pause = (pause * 2).min(PAUSE.1);
    }
}

/// [`ROUNDS`] rounds that end before `end`: the channel of the late answers when all held, else why
/// one did not (`None`: the time ended).
fn rounds(
    allowed: SocketAddr,
    refused: &[SocketAddr],
    answers: fn(SocketAddr) -> bool,
    end: Instant,
) -> Result<Result<Receiver<SocketAddr>, Option<String>>, String> {
    // One channel for all rounds: a late answer to an earlier round counts too.
    let (tx, late) = mpsc::channel();
    for _ in 0..ROUNDS {
        // The time for the allowed path, so that the round is over at `end`.
        let left = end
            .saturating_duration_since(Instant::now())
            .saturating_sub(QUIET);
        if left.is_zero() {
            return Ok(Err(None));
        }
        for &path in refused {
            let tx = tx.clone();
            std::thread::Builder::new()
                .name("policies".into())
                .stack_size(64 * 1024)
                .spawn(move || {
                    if answers(path) {
                        let _ = tx.send(path);
                    }
                })
                .map_err(|_| "cannot start the test of the network policies".to_owned())?;
        }
        if let Err(e) = TcpStream::connect_timeout(&allowed, left.min(ALLOWED_WITHIN)) {
            return Ok(Err(Some(format!(
                "the allowed path {allowed} did not connect: {}",
                e.kind()
            ))));
        }
        // `tx` lives, so an error is the timeout.
        if let Ok(path) = late.recv_timeout(QUIET) {
            return Ok(Err(Some(format!("the refused path {path} answered"))));
        }
    }
    Ok(Ok(late))
}

/// Whether `path` gives any answer: a connection, or an error other than the end of the time.
fn answered(path: SocketAddr) -> bool {
    match TcpStream::connect_timeout(&path, REFUSED_TRY) {
        Ok(_) => true,
        Err(e) => e.kind() != ErrorKind::TimedOut,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_gateway_is_read_from_the_routes() {
        // As gVisor writes it on a node with Flannel.
        let routes = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n\
            eth0\t00002A0A\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0\n\
            eth0\t00000000\t01002A0A\t0003\t0\t0\t0\t00000000\t0\t0\t0\n";
        assert_eq!(default_gateway(routes), Some(Ipv4Addr::new(10, 42, 0, 1)));
        // A default route without a gateway, no default route, no route, no text.
        for none in [
            "Iface\tDestination\tGateway\neth0\t00000000\t00000000\t0001\n",
            "Iface\tDestination\tGateway\neth0\t00002A0A\t01002A0A\t0003\n",
            "Iface\tDestination\tGateway\n",
            "",
        ] {
            assert_eq!(default_gateway(none), None, "{none:?}");
        }
    }

    /// The app's manifest can set the variables of the Kubernetes API: the node's paths stay.
    #[test]
    fn the_nodes_paths_are_always_tried() {
        let node = Ipv4Addr::new(10, 42, 0, 1);
        let own: Vec<SocketAddr> = vec![(node, 10250).into(), (node, 1).into()];
        for (host, port) in [("", ""), ("localhost", "443"), ("10.96.0.1", "x")] {
            assert_eq!(refused(node, host, port), own, "{host}:{port}");
        }
        let with_api = refused(node, "10.96.0.1", "443");
        assert_eq!(with_api[..2], own[..]);
        assert_eq!(with_api[2..], ["10.96.0.1:443".parse().unwrap()]);
    }

    /// A node that answers slowly: an answer to the first round that comes in a later one stops
    /// the start; one that comes after the wait makes the second look wait again.
    #[test]
    fn a_slow_answer_counts() {
        let open = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = open.local_addr().unwrap();
        let wait = Wait {
            refused: vec![addr],
            bound: Duration::from_millis(1200),
        };
        let e = hold_with(addr, &wait, |a| {
            std::thread::sleep(Duration::from_millis(150));
            a.port() > 0
        })
        .unwrap_err();
        assert!(e.contains("answered"), "{e}");
        let held = hold_with(addr, &wait, |a| {
            std::thread::sleep(Duration::from_millis(500));
            a.port() > 0
        })
        .unwrap();
        std::thread::sleep(Duration::from_millis(300));
        // `addr` accepts, so the wait that begins again fails.
        assert!(held.confirm(addr, &wait).is_err());
        let held = hold_with(addr, &wait, |_| false).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(held.confirm(addr, &wait), Ok(()));
    }

    /// The wait is over at its bound, also when the last round is slow.
    #[test]
    fn the_wait_ends_at_its_bound() {
        // Nobody answers there: the allowed path is silent or has no route.
        let nobody: SocketAddr = "192.0.2.1:9".parse().unwrap();
        for bound in [150, 700, 1300] {
            let wait = Wait {
                refused: vec![nobody],
                bound: Duration::from_millis(bound),
            };
            let start = Instant::now();
            assert!(hold_with(nobody, &wait, |_| false).is_err());
            let took = start.elapsed();
            assert!(took <= wait.bound + Duration::from_millis(100), "{took:?}");
        }
        // Too little time for three rounds: no start, although every round holds.
        let open = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let wait = Wait {
            refused: vec![nobody],
            bound: QUIET * 2,
        };
        assert!(hold_with(open.local_addr().unwrap(), &wait, |_| false).is_err());
    }

    #[test]
    fn nothing_to_test_is_a_failure() {
        let wait = Wait {
            refused: Vec::new(),
            bound: BOUND,
        };
        assert!(hold("127.0.0.1:1".parse().unwrap(), &wait).is_err());
    }
}
