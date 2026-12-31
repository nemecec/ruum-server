//! The gateway's listener (card GW-2): how many connections are open, and for how long a silent
//! one stays.
//!
//! - **A cap in all** ([`ConnectionConfig::most`], `RUUM_GATEWAY_CONNECTIONS`): a connection over
//!   it is closed at once, so the process never runs out of memory or file descriptors for the
//!   connections it has. The accept loop goes on, so the kubelet's TCP probes still pass and a
//!   freed place is taken at once. The cap is above the shares of open requests, held requests
//!   and WebSockets ([`crate::sandbox::HoldConfig`]) and of the bodies that the gateway reads for
//!   itself ([`crate::own_bodies`]) together: these refuse first, per client, app and tenant, with
//!   an answer.
//! - **Silent connections.** A connection that sends no request head for
//!   [`ConnectionConfig::idle`] closes, also between two requests. It is longer than the time the
//!   edge keeps an unused connection (Caddy: 2 minutes), so the edge always closes first and
//!   never sends a request into a connection that the gateway just closed.
//! - **Bounded buffers** ([`SOCKET_BUFFER`], [`HTTP_BUFFER`]), here and on the connections to the
//!   apps and the object store ([`client`]). Without them the kernel grows the buffers of a connection
//!   to megabytes: 32 visitors that did not read a large answer cost the gateway 234 MiB
//!   (measured, `examples/open_requests.rs`), so no useful share would keep it alive.
//! - **Visitors that do not read.** A connection whose peer takes no byte for
//!   [`ConnectionConfig::stall`] while the gateway has bytes for it ends, and its open slot is
//!   free. The time starts again with each byte, so a slow reader and a streaming app are fine.
//!   When the visitor lost its access, such a connection ends at once ([`Cut`], card LR-3).

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use futures::task::AtomicWaker;
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::{self, connect::HttpConnector};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use ruum_core::process::Stop;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Sleep;
use tower::ServiceExt as _;

/// The send and the receive buffer of a connection's socket, each (`SO_SNDBUF`, `SO_RCVBUF`; Linux
/// doubles the value for its own bookkeeping). Enough for 64 MiB/s at the 1 ms between the edge,
/// the gateway and an app.
pub const SOCKET_BUFFER: usize = 64 * 1024;
/// The most bytes hyper buffers per connection and direction. It also bounds the head of a request
/// (`431` over it) and of an app's answer (`502`); Node's own limit for a head is 16 KiB.
pub const HTTP_BUFFER: usize = 64 * 1024;

/// The most unused connections that a [`Client`] keeps to one address, for
/// [`KEEP_UNUSED`]. An address is a running sandbox (or the object store), and the runtime bounds
/// those per tenant; the connections of one that ended close with it.
pub const UNUSED_PER_ADDRESS: usize = 8;
/// How long a [`Client`] keeps an unused connection.
pub const KEEP_UNUSED: Duration = Duration::from_secs(30);

/// An HTTP/1.1 client with bounded buffers: hyper's own, not `reqwest`, which cannot bound them. It
/// follows no redirect and uses no proxy of the environment.
pub type Client = legacy::Client<HttpsConnector<Watched>, Body>;

/// What happened on a connection to an app since its last request that has no side effects began
/// (backlog T-101). hyper has one error for a connection that closed before the answer and for
/// one that closed inside its head, so the connection itself says which it was.
#[derive(Debug, Default)]
pub struct Exchange {
    /// Any byte came, ever.
    ever: AtomicBool,
    /// The connection had answered another request before this one.
    kept: AtomicBool,
    /// A byte came after the request began.
    answered: AtomicBool,
}

impl Exchange {
    /// Bytes go to the app. Only the start of a `GET`, `HEAD` or `OPTIONS` request begins a new
    /// exchange; after any other bytes [`Self::unanswered`] can only stay `false`.
    fn wrote(&self, bytes: &[u8]) {
        if [&b"GET "[..], b"HEAD ", b"OPTIONS "]
            .iter()
            .any(|m| bytes.starts_with(m))
        {
            self.kept
                .store(self.ever.load(Ordering::SeqCst), Ordering::SeqCst);
            self.answered.store(false, Ordering::SeqCst);
        }
    }

    fn read(&self) {
        self.ever.store(true, Ordering::SeqCst);
        self.answered.store(true, Ordering::SeqCst);
    }

    /// The request went into a kept connection, and not one byte of an answer came.
    pub fn unanswered(&self) -> bool {
        self.kept.load(Ordering::SeqCst) && !self.answered.load(Ordering::SeqCst)
    }

    /// The exchange of the connection that a request got ([`legacy::connect::capture_connection`]).
    pub fn of(captured: &legacy::connect::CaptureConnection) -> Option<Arc<Exchange>> {
        let mut extras = axum::http::Extensions::new();
        captured
            .connection_metadata()
            .as_ref()?
            .get_extras(&mut extras);
        extras.remove::<Arc<Exchange>>()
    }
}

/// An [`HttpConnector`] whose connections have an [`Exchange`].
#[derive(Clone)]
pub struct Watched(HttpConnector);

impl tower::Service<axum::http::Uri> for Watched {
    type Response = TokioIo<WatchedStream>;
    type Error = <HttpConnector as tower::Service<axum::http::Uri>>::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.0.poll_ready(cx)
    }

    fn call(&mut self, uri: axum::http::Uri) -> Self::Future {
        let connecting = self.0.call(uri);
        Box::pin(async move {
            Ok(TokioIo::new(WatchedStream {
                io: connecting.await?.into_inner(),
                exchange: Arc::default(),
            }))
        })
    }
}

/// A connection of [`Watched`].
pub struct WatchedStream {
    io: TcpStream,
    exchange: Arc<Exchange>,
}

impl legacy::connect::Connection for WatchedStream {
    fn connected(&self) -> legacy::connect::Connected {
        self.io.connected().extra(self.exchange.clone())
    }
}

impl AsyncRead for WatchedStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let r = Pin::new(&mut this.io).poll_read(cx, buf);
        if buf.filled().len() > before {
            this.exchange.read();
        }
        r
    }
}

impl AsyncWrite for WatchedStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let r = Pin::new(&mut this.io).poll_write(cx, buf);
        // Only what went out: a write that waits is polled again with the same bytes.
        if matches!(r, Poll::Ready(Ok(n)) if n > 0) {
            this.exchange.wrote(buf);
        }
        r
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_shutdown(cx)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let r = Pin::new(&mut this.io).poll_write_vectored(cx, bufs);
        if matches!(r, Poll::Ready(Ok(n)) if n > 0)
            && let Some(first) = bufs.iter().find(|b| !b.is_empty())
        {
            this.exchange.wrote(first);
        }
        r
    }
}

/// Makes the connections of a [`Client`]; each socket has `buffer` bytes for each direction.
fn connector(connect_timeout: Duration, buffer: usize) -> HttpConnector {
    let mut http = HttpConnector::new();
    http.set_connect_timeout(Some(connect_timeout));
    http.set_nodelay(true);
    http.set_send_buffer_size(Some(buffer));
    http.set_recv_buffer_size(Some(buffer));
    http
}

/// A [`Client`]. `tls`: for `https` URLs too (without it they fail).
pub fn client(connect_timeout: Duration, tls: Option<rustls::ClientConfig>) -> Client {
    let mut http = connector(connect_timeout, SOCKET_BUFFER);
    http.enforce_http(tls.is_none());
    let connector = HttpsConnectorBuilder::new()
        .with_tls_config(tls.unwrap_or_else(no_trust))
        .https_or_http()
        .enable_http1()
        .wrap_connector(Watched(http));
    legacy::Client::builder(TokioExecutor::new())
        .timer(TokioTimer::new())
        .pool_timer(TokioTimer::new())
        .pool_idle_timeout(KEEP_UNUSED)
        .pool_max_idle_per_host(UNUSED_PER_ADDRESS)
        .http1_max_buf_size(HTTP_BUFFER)
        .build(connector)
}

/// A [`Client`] that never keeps or reuses idle connections (`pool_max_idle_per_host(0)`), with
/// the same bounded socket and HTTP buffers as [`client`]. Used for the single fresh-connection
/// retry of a safe, idempotent bodyless request after a kept connection closes before the app
/// answers (backlog T-101).
pub fn fresh_client(connect_timeout: Duration) -> Client {
    let mut http = connector(connect_timeout, SOCKET_BUFFER);
    http.enforce_http(true);
    let connector = HttpsConnectorBuilder::new()
        .with_tls_config(no_trust())
        .https_or_http()
        .enable_http1()
        .wrap_connector(Watched(http));
    legacy::Client::builder(TokioExecutor::new())
        .timer(TokioTimer::new())
        .pool_timer(TokioTimer::new())
        .pool_max_idle_per_host(0)
        .http1_max_buf_size(HTTP_BUFFER)
        .build(connector)
}

fn tls_builder() -> rustls::ConfigBuilder<rustls::ClientConfig, rustls::WantsVerifier> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("the provider has the default TLS versions")
}

/// TLS that trusts the system's certificate authorities, as `reqwest` does.
pub fn system_trust() -> Result<rustls::ClientConfig, String> {
    use rustls_platform_verifier::BuilderVerifierExt as _;
    Ok(tls_builder()
        .with_platform_verifier()
        .map_err(|e| e.to_string())?
        .with_no_client_auth())
}

/// TLS that trusts nobody: no `https` URL works.
fn no_trust() -> rustls::ClientConfig {
    tls_builder()
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth()
}

/// The limits of the listener's connections (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectionConfig {
    /// Open connections in all.
    pub most: usize,
    /// How long a connection may send no request head.
    pub idle: Duration,
    /// How long the peer may take no byte that waits for it.
    pub stall: Duration,
}

impl Default for ConnectionConfig {
    fn default() -> Self {
        Self {
            most: 12_288,
            idle: Duration::from_secs(150),
            stall: Duration::from_secs(300),
        }
    }
}

/// Whether an accept failed because of the one connection it took.
fn client_gone(e: &io::Error) -> bool {
    use io::ErrorKind::{ConnectionAborted, ConnectionRefused, ConnectionReset};
    matches!(
        e.kind(),
        ConnectionAborted | ConnectionRefused | ConnectionReset
    )
}

/// How often a [`Warning`] is written at most.
const WARNING_EVERY: u64 = 10;

/// The seconds since the first call, from 1 on. A change of the wall clock does not move them.
pub(crate) fn monotonic_secs() -> u64 {
    static ORIGIN: OnceLock<std::time::Instant> = OnceLock::new();
    ORIGIN
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs()
        .saturating_add(1)
}

/// A warning that a client can cause as often as it wants: written at most once each
/// [`WARNING_EVERY`] seconds, with the number of those left out before it.
pub(crate) struct Warning {
    /// The second ([`monotonic_secs`]) of the last one (0: none yet).
    last: AtomicU64,
    left_out: AtomicU64,
}

impl Warning {
    pub(crate) const fn new() -> Self {
        Self {
            last: AtomicU64::new(0),
            left_out: AtomicU64::new(0),
        }
    }

    /// `Some`: write it now, with the number left out since the last one.
    pub(crate) fn due(&self) -> Option<u64> {
        self.due_at(monotonic_secs())
    }

    fn due_at(&self, now: u64) -> Option<u64> {
        let last = self.last.load(Ordering::Relaxed);
        let due = (last == 0 || now >= last.saturating_add(WARNING_EVERY))
            && self
                .last
                .compare_exchange(last, now.max(1), Ordering::Relaxed, Ordering::Relaxed)
                .is_ok();
        if due {
            return Some(self.left_out.swap(0, Ordering::Relaxed));
        }
        self.left_out.fetch_add(1, Ordering::Relaxed);
        None
    }
}

/// How long the connections that are cut get to close.
const CUT_LIMIT: Duration = Duration::from_millis(500);

/// Serves `app` on `listener` (HTTP/1.1, with upgrades) within `config`, until `stop`: then it takes
/// no new connection, an unused one closes, and an answer that runs, also an upgraded connection,
/// may go on for `drain`. What is open after that is cut. Returns how many.
pub async fn serve(
    listener: TcpListener,
    app: Router,
    config: ConnectionConfig,
    stop: Stop,
    drain: Duration,
) -> io::Result<usize> {
    // Accepted sockets inherit both.
    let socket = socket2::SockRef::from(&listener);
    socket.set_send_buffer_size(SOCKET_BUFFER)?;
    socket.set_recv_buffer_size(SOCKET_BUFFER)?;
    let places = Arc::new(tokio::sync::Semaphore::new(config.most));
    let (cut_now, cut) = ruum_core::process::stop_pair();
    let stopped = stop.clone().stopped();
    tokio::pin!(stopped);
    loop {
        let accepted = tokio::select! {
            biased;
            () = &mut stopped => break,
            a = listener.accept() => a,
        };
        let (stream, peer) = match accepted {
            Ok(x) => x,
            // The client went away before the accept: nothing is wrong here, the next one waits.
            Err(e) if client_gone(&e) => continue,
            Err(e) => {
                tracing::warn!(target: "ruum::gateway", error = %e, "accept failed");
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let Ok(place) = places.clone().try_acquire_owned() else {
            static WARNING: Warning = Warning::new();
            if let Some(more) = WARNING.due() {
                tracing::warn!(target: "ruum::gateway", more, "a connection was closed at the connection cap");
            }
            continue;
        };
        let (app, stop, cut) = (app.clone(), stop.clone(), cut.clone());
        tokio::spawn(async move {
            let current = Current::default();
            let io = Stalling {
                stream,
                limit: config.stall,
                waiting: None,
                current: current.clone(),
                // With the stream, not with this task: an upgraded connection outlives the task.
                _place: place,
            };
            let service = hyper::service::service_fn(
                move |mut req: hyper::Request<hyper::body::Incoming>| {
                    req.extensions_mut().insert(ConnectInfo::<SocketAddr>(peer));
                    let cut = Arc::new(Cut::default());
                    req.extensions_mut().insert(cut.clone());
                    let (answer, current) =
                        (app.clone().oneshot(req.map(Body::new)), current.clone());
                    async move {
                        let answer = answer.await;
                        // Only now: hyper can take a request while it still writes the answer before,
                        // and takes no answer before that one's body is gone.
                        *current.lock().unwrap_or_else(|e| e.into_inner()) = cut;
                        answer
                    }
                },
            );
            let connection = hyper::server::conn::http1::Builder::new()
                .timer(TokioTimer::new())
                .max_buf_size(HTTP_BUFFER)
                .header_read_timeout(config.idle)
                .serve_connection(TokioIo::new(io), service)
                .with_upgrades();
            tokio::pin!(connection);
            tokio::select! {
                _ = connection.as_mut() => return,
                () = stop.stopped() => {}
            }
            // The answer that runs is the last one of this connection.
            connection.as_mut().graceful_shutdown();
            tokio::select! {
                _ = connection => {}
                () = cut.stopped() => {}
            }
        });
    }
    drop(listener);
    // Every connection holds its place until its socket is closed, an upgraded one too.
    let open = || config.most - places.available_permits();
    let ended = async || {
        while open() > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let _ = tokio::time::timeout(drain, ended()).await;
    let left = open();
    // The requests end here, so their counts are there for the last write.
    cut_now.stop();
    let _ = tokio::time::timeout(CUT_LIMIT, ended()).await;
    Ok(left)
}

/// Ends the connection of one request when its visitor does not read (an extension of the request).
/// hyper asks the body of an answer for nothing while it waits for such a visitor, so the body
/// cannot say that the access ended.
#[derive(Debug, Default)]
pub(crate) struct Cut {
    cut: AtomicBool,
    writer: AtomicWaker,
}

impl Cut {
    /// From now on no write of this exchange waits for the visitor.
    pub(crate) fn cut(&self) {
        self.cut.store(true, Ordering::SeqCst);
        self.writer.wake();
    }

    fn is_cut(&self, cx: &Context<'_>) -> bool {
        self.writer.register(cx.waker());
        self.cut.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) fn was_cut(&self) -> bool {
        self.cut.load(Ordering::SeqCst)
    }
}

/// The [`Cut`] of the answer that a connection writes now. Each has its own, so one that comes late
/// does not reach the next answer, which can be another visitor's (the edge shares connections).
type Current = Arc<Mutex<Arc<Cut>>>;

/// A visitor's connection with its place under the cap: a write that waits longer than `limit`,
/// or waits when the access ended, fails.
struct Stalling {
    stream: TcpStream,
    limit: Duration,
    waiting: Option<Pin<Box<Sleep>>>,
    current: Current,
    _place: tokio::sync::OwnedSemaphorePermit,
}

impl Stalling {
    /// Passes a finished write on; a waiting one fails once it waited for `limit`.
    fn watch<T>(&mut self, cx: &mut Context<'_>, r: Poll<io::Result<T>>) -> Poll<io::Result<T>> {
        if r.is_ready() {
            self.waiting = None;
            return r;
        }
        let current = self.current.lock().unwrap_or_else(|e| e.into_inner());
        if current.is_cut(cx) {
            return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into()));
        }
        drop(current);
        let limit = self.limit;
        let sleep = self
            .waiting
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(limit)));
        match sleep.as_mut().poll(cx) {
            Poll::Ready(()) => {
                tracing::info!(target: "ruum::gateway", "a connection ended: its peer took no bytes");
                Poll::Ready(Err(io::ErrorKind::TimedOut.into()))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl AsyncRead for Stalling {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for Stalling {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let r = Pin::new(&mut self.stream).poll_write(cx, buf);
        self.watch(cx, r)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let r = Pin::new(&mut self.stream).poll_write_vectored(cx, bufs);
        self.watch(cx, r)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_warning_that_repeats_is_written_once_and_counted() {
        let w = Warning::new();
        assert_eq!(w.due_at(1_000), Some(0));
        for _ in 0..3 {
            assert_eq!(w.due_at(1_000 + WARNING_EVERY - 1), None);
        }
        assert_eq!(w.due_at(1_000 + WARNING_EVERY), Some(3));
        assert_eq!(w.due_at(1_000 + WARNING_EVERY), None);
        // It counts the time of this process, not the wall clock (decades since the epoch).
        let w = Warning::new();
        assert_eq!(w.due(), Some(0));
        assert!((1..100_000_000).contains(&w.last.load(Ordering::Relaxed)));
    }

    /// Both buffers of a connection to an app are set, so the kernel does not grow them. It asks
    /// the socket: how far a kernel grows a buffer that nobody set depends on the machine (the
    /// strict check of run 42: `an_unread_answer_costs_the_gateway_little_memory` alone does not
    /// notice a missing receive buffer on a GitHub runner).
    #[tokio::test]
    async fn a_connection_to_an_app_has_bounded_buffers() {
        // Not the kernel's default of any system (Linux: 128 KiB, and it doubles a set value).
        const SMALL: usize = 24 * 1024;
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let uri = format!("http://{}/", l.local_addr().unwrap());
        let io = connector(Duration::from_secs(5), SMALL)
            .oneshot(uri.parse::<hyper::Uri>().unwrap())
            .await
            .unwrap();
        let socket = socket2::SockRef::from(io.inner());
        for size in [
            socket.recv_buffer_size().unwrap(),
            socket.send_buffer_size().unwrap(),
        ] {
            assert!((SMALL..=2 * SMALL).contains(&size), "{size}");
        }
    }

    #[test]
    fn an_exchange_is_unanswered_only_on_a_kept_connection_without_a_byte() {
        let e = Exchange::default();
        e.wrote(b"GET / HTTP/1.1\r\n");
        // A new connection: that the app closed it is the app's doing.
        assert!(!e.unanswered());
        e.read();
        e.wrote(b"GET /2 HTTP/1.1\r\n");
        assert!(e.unanswered());
        // The rest of a long head changes nothing; a byte of an answer does, also in between.
        e.wrote(b"x-more: 1\r\n\r\n");
        assert!(e.unanswered());
        e.read();
        assert!(!e.unanswered());
        e.wrote(b"x-more: 2\r\n\r\n");
        assert!(!e.unanswered());
        e.wrote(b"POST / HTTP/1.1\r\n");
        assert!(!e.unanswered());
    }

    #[test]
    fn only_an_accept_that_lost_its_client_goes_on_at_once() {
        use io::ErrorKind::{ConnectionAborted, ConnectionReset, Other};
        assert!(client_gone(&ConnectionAborted.into()));
        assert!(client_gone(&ConnectionReset.into()));
        assert!(!client_gone(&Other.into()));
    }
}
