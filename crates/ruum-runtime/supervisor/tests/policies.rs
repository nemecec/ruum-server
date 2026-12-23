//! The supervisor asks for the launch data only when the network policies hold for its pod (card
//! SBX-3). Local ports stand for the paths: one is open (it accepts), refuses (no listener) or is
//! silent (a listener with a full queue: the kernel drops each new SYN, as the policy agent does).
//! Linux only (the build server and CI).
#![cfg(target_os = "linux")]

use ruum_supervisor::policies::{QUIET, ROUNDS, Wait, hold};
use ruum_supervisor::run::{Options, Source, load};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

fn bound() -> socket2::Socket {
    let s = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
    s.bind(&SocketAddr::from(([127, 0, 0, 1], 0)).into())
        .unwrap();
    s
}

/// A listener with a queue of `n` (std's is long).
fn short_queue(n: i32) -> TcpListener {
    let s = bound();
    s.listen(n).unwrap();
    s.into()
}

/// A silent path, while the values live: a listener whose queue the test filled.
struct Silent {
    listener: TcpListener,
    _fill: Vec<TcpStream>,
}

impl Silent {
    fn new() -> Self {
        let listener = short_queue(1);
        let addr = listener.local_addr().unwrap();
        let mut fill = Vec::new();
        while let Ok(c) = TcpStream::connect_timeout(&addr, Duration::from_millis(300)) {
            fill.push(c);
            assert!(fill.len() < 16, "the queue does not fill");
        }
        Self {
            listener,
            _fill: fill,
        }
    }

    fn addr(&self) -> SocketAddr {
        self.listener.local_addr().unwrap()
    }
}

/// An open path that counts its connections.
fn open() -> (SocketAddr, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let n = Arc::new(AtomicUsize::new(0));
    let count = n.clone();
    std::thread::spawn(move || {
        for _ in l.incoming() {
            count.fetch_add(1, Ordering::SeqCst);
        }
    });
    (addr, n)
}

fn wait(refused: &[SocketAddr], bound_ms: u64) -> Wait {
    Wait {
        refused: refused.to_vec(),
        bound: Duration::from_millis(bound_ms),
    }
}

#[test]
fn the_policies_hold_when_every_refused_path_is_silent() {
    let (a, b, c) = (Silent::new(), Silent::new(), Silent::new());
    let (allowed, tries) = open();
    let held = hold(allowed, &wait(&[a.addr(), b.addr(), c.addr()], 5000)).unwrap();
    let took = held.after;
    assert_eq!(held.before, None);
    assert!(took >= QUIET * ROUNDS, "{took:?}");
    // The cost of a start whose policies hold already: the rounds and little more.
    assert!(
        took < QUIET * ROUNDS + Duration::from_millis(500),
        "{took:?}"
    );
    assert_eq!(tries.load(Ordering::SeqCst), ROUNDS as usize);
}

/// The path opens and closes as in a pod's first moment: open, then silent for good.
#[test]
fn a_start_waits_until_the_paths_close() {
    let l = short_queue(2);
    let other = Silent::new();
    let (allowed, _) = open();
    // The first tries fill the queue of `l`; from then on it is silent.
    let paths = wait(&[l.local_addr().unwrap(), other.addr()], 9000);
    let held = hold(allowed, &paths).unwrap();
    let took = held.after;
    let line = held.to_string();
    assert!(
        line.starts_with("the network policies hold after "),
        "{line}"
    );
    assert!(
        line.contains(&format!("{} answered", paths.refused[0])),
        "{line}"
    );
    assert!(
        took >= QUIET * ROUNDS + Duration::from_millis(50),
        "{took:?}"
    );
    l.set_nonblocking(true).unwrap();
    let mut first = 0;
    while l.accept().is_ok() {
        first += 1;
    }
    assert!(first >= 2, "the path was open for {first} tries only");
}

/// One refused path that answers is enough, whatever the others do: a listener can be silent for
/// another reason. A port without a listener answers with an error.
#[test]
fn one_answer_of_a_refused_path_stops_the_start() {
    let silent = Silent::new();
    let (allowed, _) = open();
    let (listening, _) = open();
    // Bound without `listen`, so no other test gets the port.
    let no_listener = bound();
    let closed = no_listener.local_addr().unwrap().as_socket().unwrap();
    for path in [listening, closed] {
        let start = Instant::now();
        let e = hold(allowed, &wait(&[silent.addr(), path], 1200)).unwrap_err();
        assert!(e.contains(&format!("{path} answered")), "{e}");
        assert!(e.contains("the app was not started"), "{e}");
        assert!(start.elapsed() < Duration::from_secs(5), "no bound");
    }
}

/// A pod whose whole network is silent proves no policy: the allowed path must connect.
#[test]
fn a_silent_network_stops_the_start() {
    let (a, allowed) = (Silent::new(), Silent::new());
    let e = hold(allowed.addr(), &wait(&[a.addr()], 1200)).unwrap_err();
    assert!(e.contains("did not connect"), "{e}");
}

/// The launch data stay at the server until the policies hold: a run that never gets that far
/// took no launch, so the driver reports its end as the platform's.
#[test]
fn no_launch_request_before_the_policies_hold() {
    let d = std::env::temp_dir().join(format!("ruum-policies-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let id = d.join("id");
    std::fs::write(&id, "projected-token").unwrap();
    // The listener: it counts the connections that carry a request.
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = l.local_addr().unwrap();
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let mut s = s.unwrap();
            let mut b = [0u8; 1024];
            if s.read(&mut b).is_ok_and(|n| n > 0) {
                count.fetch_add(1, Ordering::SeqCst);
                let _ = s.write_all(b"HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\n\r\n");
            }
        }
    });
    let source = Source::Http {
        base,
        identity: id,
        pin: None,
    };
    let mut opts = Options::new(source, d.join("token"));
    let (answers, _) = open();
    opts.policies = Some(wait(&[answers], 600));
    let e = load(&opts).unwrap_err();
    assert!(e.contains("the network policies do not hold"), "{e}");
    assert_eq!(asked.load(Ordering::SeqCst), 0, "a launch was asked for");
    let silent = Silent::new();
    opts.policies = Some(wait(&[silent.addr()], 5000));
    let e = load(&opts).unwrap_err();
    assert!(e.contains("403"), "{e}");
    assert_eq!(asked.load(Ordering::SeqCst), 1);
}

/// The binary of a Kubernetes sandbox always waits. Here the Kubernetes API answers, so it ends
/// with the exit code of a failed launch after its bound, and sends no request.
#[test]
fn the_binary_waits_on_kubernetes() {
    let d = std::env::temp_dir().join(format!("ruum-policies-bin-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("id"), "projected-token").unwrap();
    let (listener, _) = open();
    let (api, tries) = open();
    let start = Instant::now();
    let o = Command::new(env!("CARGO_BIN_EXE_ruum-supervisor"))
        .args(["run", "--launch-url", &format!("http://{listener}")])
        .arg("--identity-file")
        .arg(d.join("id"))
        .arg("--token-file")
        .arg(d.join("token"))
        .env("KUBERNETES_SERVICE_HOST", "127.0.0.1")
        .env("KUBERNETES_SERVICE_PORT", api.port().to_string())
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(125), "{err}");
    assert!(err.contains("the network policies do not hold"), "{err}");
    assert!(tries.load(Ordering::SeqCst) > ROUNDS as usize);
    assert!(start.elapsed() < Duration::from_secs(20));
}
