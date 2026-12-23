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
//! has answered [`quiet`] after that: at least [`QUIET`], and longer on a slow node or in a sandbox
//! with little CPU, where the allowed path connects late too. An answer that comes later still
//! counts against the rounds after it, and from then on every round lasts at least as long as the
//! slowest answer took: a path that answered late once is not taken for silent. Only an answer
//! slower than all three rounds, of a path that never answered faster, is taken for silence: every
//! try has an end. The answers that count here are made by the kernel of the pod's own node,
//! which also carries the allowed connection.
//!
//! The wait is before the launch request, so a pod whose policies never hold gets no secret and
//! no token, and the driver reports its end as the platform's, not as a crash of the app (the
//! run's seal names no launch of the pod).

use crate::run::forwarded;
use nix::sys::signal::SigmaskHow;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How many rounds in a row must hold.
pub const ROUNDS: u32 = 3;
/// How long every refused path must stay silent after the allowed one connected, at least.
pub const QUIET: Duration = Duration::from_millis(100);
/// And at least so many times as long as the allowed path took.
const QUIET_TIMES: u32 = 3;
/// How long the allowed path may take to connect.
const ALLOWED_WITHIN: Duration = Duration::from_millis(500);
/// How long one try of a refused path listens for an answer: the longest round.
const REFUSED_TRY: Duration = Duration::from_millis(2000);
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

/// The refused paths. The two variables of the API are the kubelet's: the driver keeps an app's own
/// values of them out of the container's environment (`steers_programs` in `src/kube/pod.rs`). The
/// node's two paths come from the route, not from a variable, and are always tried.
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
#[derive(Clone, Debug)]
pub struct Held {
    pub after: Duration,
    /// Why the last round that did not hold did not, if there was one.
    pub before: Option<String>,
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

/// An answer of a refused path, and how long after the start of its try it came.
struct Answer {
    path: SocketAddr,
    took: Duration,
}

/// The tries of the refused paths. One channel for the whole wait, so an answer counts whenever it
/// comes, also to a try of a round that did not hold.
struct Tries<'a> {
    refused: &'a [SocketAddr],
    answers: fn(SocketAddr) -> bool,
    tx: mpsc::Sender<Answer>,
    rx: mpsc::Receiver<Answer>,
    /// How long the slowest answer so far took: no round is shorter.
    slowest: Duration,
}

impl<'a> Tries<'a> {
    fn new(refused: &'a [SocketAddr], answers: fn(SocketAddr) -> bool) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            refused,
            answers,
            tx,
            rx,
            slowest: Duration::ZERO,
        }
    }

    /// Tries every refused path once, each in a thread of its own. The threads can outlive the
    /// wait (by [`REFUSED_TRY`] at most), so they must never take a signal that the supervisor
    /// forwards to the app: they get these signals blocked from their first moment, with the mask
    /// of this thread, which then gets its own mask back (a `SIGTERM` during the wait ends the
    /// supervisor).
    fn start(&self) -> Result<(), String> {
        let failed = || "cannot start the test of the network policies".to_owned();
        let mask = forwarded()
            .thread_swap_mask(SigmaskHow::SIG_BLOCK)
            .map_err(|_| failed())?;
        let started = self.refused.iter().try_for_each(|&path| {
            let (tx, answers, start) = (self.tx.clone(), self.answers, Instant::now());
            std::thread::Builder::new()
                .name("policies".into())
                .stack_size(64 * 1024)
                .spawn(move || {
                    if answers(path) {
                        let took = start.elapsed().min(REFUSED_TRY);
                        let _ = tx.send(Answer { path, took });
                    }
                })
                .map(drop)
        });
        mask.thread_set_mask().map_err(|_| failed())?;
        started.map_err(|_| failed())
    }

    /// The first answer within `quiet`.
    fn answer(&mut self, quiet: Duration) -> Option<SocketAddr> {
        // `tx` lives, so an error is the timeout.
        let a = self.rx.recv_timeout(quiet).ok()?;
        self.slowest = self.slowest.max(a.took);
        Some(a.path)
    }

    /// Takes the answers that came since the last round. They fail no new round, because it asks
    /// each path again, but it listens as long as the slowest of them took.
    fn between(&mut self) {
        for a in self.rx.try_iter() {
            self.slowest = self.slowest.max(a.took);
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
    let mut tries = Tries::new(&wait.refused, answers);
    loop {
        tries.between();
        let why = match rounds(allowed, &mut tries, end)? {
            Ok(()) => {
                return Ok(Held {
                    after: start.elapsed(),
                    before,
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

/// The silence that a round needs after the allowed path took `allowed_took` to connect.
fn quiet(allowed_took: Duration) -> Duration {
    QUIET.max(allowed_took * QUIET_TIMES)
}

/// [`ROUNDS`] rounds that end before `end`. `Err` inside: why one did not hold (`None`: the time
/// ended).
fn rounds(
    allowed: SocketAddr,
    tries: &mut Tries<'_>,
    end: Instant,
) -> Result<Result<(), Option<String>>, String> {
    for _ in 0..ROUNDS {
        // The time for the allowed path, so that the round is over at `end`.
        let left = end
            .saturating_duration_since(Instant::now())
            .saturating_sub(QUIET);
        if left.is_zero() {
            return Ok(Err(None));
        }
        tries.start()?;
        let started = Instant::now();
        if let Err(e) = TcpStream::connect_timeout(&allowed, left.min(ALLOWED_WITHIN)) {
            return Ok(Err(Some(format!(
                "the allowed path {allowed} did not connect: {}",
                e.kind()
            ))));
        }
        let quiet = quiet(started.elapsed()).max(tries.slowest);
        if Instant::now() + quiet > end {
            return Ok(Err(None));
        }
        if let Some(path) = tries.answer(quiet) {
            return Ok(Err(Some(format!("the refused path {path} answered"))));
        }
    }
    Ok(Ok(()))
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
    use std::sync::atomic::{AtomicUsize, Ordering};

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

    /// The node's paths do not depend on the variables of the Kubernetes API.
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

    /// An answer to the first round that comes in a later one stops the start.
    #[test]
    fn a_slow_answer_counts() {
        let open = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = open.local_addr().unwrap();
        let wait = Wait {
            refused: vec![addr],
            bound: Duration::from_millis(1200),
        };
        let e = hold_with(addr, &wait, |a| {
            std::thread::sleep(Duration::from_millis(250));
            a.port() > 0
        })
        .unwrap_err();
        assert!(e.contains("answered"), "{e}");
    }

    /// One path answers at once in the first rounds and is silent then; another one always needs
    /// longer than three rounds. Its answers belong to rounds that did not hold, and still count,
    /// and the later rounds are long enough to hear it again (Kimi round 4 of SBX-3).
    #[test]
    fn a_late_answer_counts_after_a_round_that_did_not_hold() {
        static QUICK: AtomicUsize = AtomicUsize::new(0);
        let open = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (quick, slow): (SocketAddr, SocketAddr) = (
            "192.0.2.1:1".parse().unwrap(),
            "192.0.2.1:2".parse().unwrap(),
        );
        let wait = Wait {
            refused: vec![quick, slow],
            bound: Duration::from_millis(5000),
        };
        let e = hold_with(open.local_addr().unwrap(), &wait, |a| {
            if a.port() == 1 {
                return QUICK.fetch_add(1, Ordering::SeqCst) < 2;
            }
            std::thread::sleep(Duration::from_millis(400));
            true
        })
        .unwrap_err();
        assert!(e.contains(&format!("{slow} answered")), "{e}");
    }

    /// An answer that came between two rounds, when nobody waited for one: the later rounds are long
    /// enough to hear the same path again, although it needs longer than three short rounds.
    #[test]
    fn a_path_that_was_slow_once_is_heard_again() {
        let open = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let slow = ["192.0.2.1:2".parse().unwrap()];
        let took = QUIET * (ROUNDS + 1);
        let mut tries = Tries::new(&slow, |_| {
            std::thread::sleep(QUIET * (ROUNDS + 1));
            true
        });
        tries.start().unwrap();
        std::thread::sleep(took * 2);
        tries.between();
        let end = Instant::now() + BOUND;
        let why = rounds(open.local_addr().unwrap(), &mut tries, end).unwrap();
        let why = why.unwrap_err().expect("time for the rounds");
        assert!(why.contains("answered"), "{why}");
    }

    /// Where the allowed path connects late, the refused ones get as much more time.
    #[test]
    fn a_slow_node_gets_more_time() {
        let ms = Duration::from_millis;
        assert_eq!(quiet(ms(0)), QUIET);
        assert_eq!(quiet(ms(20)), QUIET);
        assert_eq!(quiet(ms(200)), ms(600));
        assert!(ALLOWED_WITHIN + quiet(ALLOWED_WITHIN) <= REFUSED_TRY);
        assert!(REFUSED_TRY * ROUNDS < BOUND);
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
