//! Signals around the wait for the network policies (card SBX-3, review). A `SIGTERM` soon after the
//! wait reaches the app: the wait's threads, which live a little longer, do not take it. A `SIGTERM`
//! during the wait ends the supervisor at once.
//!
//! The supervisor in init mode starts itself again (`exec`), and the binary's own paths cannot be
//! silent outside a cluster. So this test has no harness: its program is also the supervisor.
//! Linux only (the build server and CI).

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
fn main() {
    linux::main();
}

#[cfg(target_os = "linux")]
mod linux {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;
    use ruum_supervisor::policies::Wait;
    use ruum_supervisor::run::{self, Options, Source};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::os::unix::process::ExitStatusExt;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    pub fn main() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        match args.first().map(String::as_str) {
            Some("exec") => {
                let e = run::exec_app(&args[2..]);
                panic!("the app did not start: {e}");
            }
            Some("supervise") => supervise(&args[1..]),
            // `cargo test -- --list`: this program lists no test.
            _ if args.iter().any(|a| a == "--list") => {}
            _ => {
                a_sigterm_after_the_wait_reaches_the_app();
                a_sigterm_during_the_wait_ends_the_supervisor();
                println!("wait_signals: 2 passed");
            }
        }
    }

    /// `supervise <listener> <folder> <refused path>`: the supervisor of a sandbox with this path.
    fn supervise(args: &[String]) {
        let d = Path::new(&args[1]);
        let source = Source::Http {
            base: args[0].parse().unwrap(),
            identity: d.join("id"),
            pin: None,
        };
        let mut opts = Options::new(source, d.join("token"));
        opts.init = true;
        opts.policies = Some(Wait {
            refused: vec![args[2].parse().unwrap(); 3],
            bound: Duration::from_secs(10),
        });
        let launch = run::load(&opts).unwrap();
        let code = run::supervise(
            &opts,
            launch,
            Box::new(std::io::stdout()),
            Box::new(std::io::stderr()),
        );
        std::process::exit(code);
    }

    fn start(name: &str, listener: SocketAddr, refused: SocketAddr) -> Child {
        let d = std::env::temp_dir().join(format!("ruum-wait-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("id"), "projected-token").unwrap();
        Command::new(std::env::current_exe().unwrap())
            .args(["supervise", &listener.to_string()])
            .arg(&d)
            .arg(refused.to_string())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    }

    fn sigterm(c: &Child) {
        kill(Pid::from_raw(c.id() as i32), Signal::SIGTERM).unwrap();
    }

    /// A listener that answers every request with the launch of an app with a `TERM` trap.
    fn launches() -> SocketAddr {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        // It ends by itself after some 10 s, so that a failure leaves no process behind.
        let app = "trap 'echo got-term; exit 0' TERM; echo ready; \
                   i=0; while [ $i -lt 200 ]; do i=$((i+1)); sleep 0.05; done; exit 3";
        let body = serde_json::json!({
            "v": 1, "argv": ["/bin/sh", "-c", app], "env": [], "token": "tok-tok-tok",
        })
        .to_string();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let (mut s, body) = (s.unwrap(), body.clone());
                std::thread::spawn(move || {
                    let mut b = [0u8; 4096];
                    if s.read(&mut b).is_ok_and(|n| n > 0) {
                        let _ = write!(
                            s,
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        );
                    }
                });
            }
        });
        addr
    }

    /// A silent path: a listener whose full queue drops each new connection.
    fn silent() -> (socket2::Socket, Vec<TcpStream>, SocketAddr) {
        let s = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
        s.bind(&SocketAddr::from(([127, 0, 0, 1], 0)).into())
            .unwrap();
        s.listen(1).unwrap();
        let addr = s.local_addr().unwrap().as_socket().unwrap();
        let mut fill = Vec::new();
        while let Ok(c) = TcpStream::connect_timeout(&addr, Duration::from_millis(300)) {
            fill.push(c);
            assert!(fill.len() < 16, "the queue does not fill");
        }
        (s, fill, addr)
    }

    fn a_sigterm_after_the_wait_reaches_the_app() {
        let listener = launches();
        let (_queue, _fill, refused) = silent();
        for after_ms in [0, 200, 800] {
            let mut c = start("after", listener, refused);
            let mut out = BufReader::new(c.stdout.take().unwrap());
            let mut text = String::new();
            while !text.contains("ready\n") {
                assert!(out.read_line(&mut text).unwrap() > 0, "no app: {text:?}");
            }
            assert!(text.contains("the network policies hold"), "{text:?}");
            std::thread::sleep(Duration::from_millis(after_ms));
            // The case is real only while a thread of the wait lives.
            let threads = std::fs::read_dir(format!("/proc/{}/task", c.id()))
                .unwrap()
                .filter_map(|t| std::fs::read_to_string(t.unwrap().path().join("comm")).ok())
                .filter(|n| n.trim() == "policies")
                .count();
            assert!(threads > 0, "no thread of the wait after {after_ms} ms");
            sigterm(&c);
            out.read_to_string(&mut text).unwrap();
            let status = c.wait().unwrap();
            assert_eq!(status.code(), Some(0), "{after_ms} ms: {status} {text:?}");
            assert!(text.contains("got-term"), "{after_ms} ms: {text:?}");
        }
    }

    fn a_sigterm_during_the_wait_ends_the_supervisor() {
        let listener = launches();
        // The refused path answers, so the wait goes on for its 10 s.
        let mut c = start("during", listener, listener);
        std::thread::sleep(Duration::from_millis(700));
        assert!(c.try_wait().unwrap().is_none(), "the wait is over");
        let sent = Instant::now();
        sigterm(&c);
        let status = c.wait().unwrap();
        assert_eq!(status.signal(), Some(Signal::SIGTERM as i32), "{status}");
        assert!(sent.elapsed() < Duration::from_secs(2));
    }
}
