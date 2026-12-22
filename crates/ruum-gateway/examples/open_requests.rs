//! Measures what open proxied requests cost a gateway (card GW-2): the numbers behind the open
//! shares of `sandbox::HoldConfig` and the connection cap. Not part of the product.
//!
//! Two processes, so that the gateway's memory is its own; the gateway runs in a container with
//! the memory limit of `deploy/staging/charts/ruum/values.yaml`:
//!
//! ```sh
//! cargo build --release -p ruum-gateway --example open_requests
//! docker run -d --rm --name gw --memory 256m --memory-swap 256m --network host \
//!   -v "$CARGO_TARGET_DIR/release/examples:/b:ro" \
//!   -v /etc/ssl/certs:/etc/ssl/certs:ro ubuntu:24.04 /b/open_requests gateway 18494 18495
//! open_requests load quiet 18494 18495 256 512 1024     # then the other kinds
//! ```
//!
//! `load` starts the app on the second port, opens more and more requests of one kind through the
//! gateway, and after each step waits, checks that a new request is still answered and prints the
//! steps. Read the container's memory meanwhile from `/sys/fs/cgroup/memory.{current,stat}`.
//!
//! - `quiet`: an answer that sent one line and stays open (server-sent events, a long poll);
//! - `stuck`: the app sends without end and the visitor does not read (the worst answer);
//! - `paused`: `stuck`, but the visitor first reads 32 MiB, so the kernel has seen a fast reader
//!   and may have grown its buffers;
//! - `upload`: the visitor sends without end (up to the body limit) and the app does not read;
//! - `both`: `stuck` and `upload` in one request (the most that one open request can cost);
//! - `socket`: a WebSocket whose app sends without end and whose visitor does not read;
//! - `static`: a static file whose visitor does not read (the object store is the app here, over
//!   plain HTTP);
//! - `idle`: a connection without a request;
//! - `speed`: downloads 1 GiB through the gateway, one request at a time, and prints the rate.
//!
//! It stops by itself after the last step.

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::Request;
use axum::response::Response;
use futures::StreamExt as _;
use ruum_core::identity::app_sign_in::wire::*;
use ruum_core::{NodeId, TenantId};
use ruum_gateway::core_api::{CoreApi, CoreResult};
use ruum_gateway::host::{MemoryHostLookup, Resolved};
use ruum_gateway::sandbox::{HoldConfig, Sandboxes};
use ruum_gateway::static_files::{FileStream, HttpSiteFiles, LinkAnswer, SiteFiles};
use ruum_gateway::token::UserTokenSigner;
use ruum_gateway::{Config, Gateway};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const DOMAIN: &str = "ruumapps.localhost";
const HOST: &str = "garden.acme.ruumapps.localhost";
const STATIC_HOST: &str = "photos.acme.ruumapps.localhost";
/// What `speed` downloads.
const SPEED_BYTES: usize = 1 << 30;

/// A core that knows two approved public apps: one in a sandbox, and one static.
struct OneApp {
    url: String,
    static_app: NodeId,
    objects: HttpSiteFiles,
}

#[async_trait]
impl CoreApi for OneApp {
    async fn deployment(&self, q: &DeploymentQuery) -> CoreResult<Option<DeploymentInfo>> {
        Ok(serde_json::from_value(serde_json::json!({
            "environment": "live", "access": "public", "public_approved": true,
            "serving": true, "sandbox": q.app_id != self.static_app
        }))
        .expect("a deployment"))
    }
    async fn redeem(&self, _: &RedeemRequest) -> CoreResult<Option<RedeemResponse>> {
        Ok(None)
    }
    async fn session(&self, _: &SessionRequest) -> CoreResult<Option<SessionInfo>> {
        Ok(None)
    }
    async fn end_session(&self, _: &EndSessionRequest) -> CoreResult<()> {
        Ok(())
    }
    async fn agent(&self, _: &AgentRequest) -> CoreResult<AgentAnswer> {
        Ok(AgentAnswer::Foreign)
    }
    async fn partner_key(&self, _: &PartnerKeyQuery) -> CoreResult<Option<PartnerKeyInfo>> {
        Ok(None)
    }
}

#[async_trait]
impl Sandboxes for OneApp {
    async fn upstream(&self, _: &UpstreamQuery) -> CoreResult<UpstreamAnswer> {
        Ok(UpstreamAnswer::Ready {
            url: self.url.clone(),
        })
    }
}

#[async_trait]
impl SiteFiles for OneApp {
    async fn link(&self, _: &StaticFileQuery) -> CoreResult<LinkAnswer> {
        Ok(LinkAnswer::File(
            serde_json::from_value(serde_json::json!({
                "url": format!("{}/stuck", self.url), "hash": "x", "size": 512 << 20,
                "type": "video/mp4"
            }))
            .expect("a link"),
        ))
    }
    async fn open(&self, link: &StaticFileLink) -> CoreResult<FileStream> {
        self.objects.open(link).await
    }
}

async fn gateway(port: u16, app: u16) {
    let static_app = NodeId::new();
    let core = Arc::new(OneApp {
        url: format!("http://127.0.0.1:{app}"),
        static_app,
        objects: HttpSiteFiles::new("http://127.0.0.1:9").expect("a client"),
    });
    let hosts = Arc::new(MemoryHostLookup::default());
    for (host, app_id) in [(HOST, NodeId::new()), (STATIC_HOST, static_app)] {
        hosts.set(
            ruum_gateway::host::parse(host, DOMAIN).expect("a host"),
            Resolved {
                tenant_id: TenantId::new(),
                app_id,
                deployment_id: uuid::Uuid::now_v7(),
            },
        );
    }
    let config = Config {
        apps_domain: DOMAIN.into(),
        platform_url: "https://ruum.localhost".into(),
        ui_origin: "https://ruum.localhost".into(),
    };
    let tokens = UserTokenSigner::generate("https://ruum.localhost");
    let gw = Gateway::new(config, hosts, core.clone(), tokens, core.clone()).with_sandboxes(
        core,
        HoldConfig {
            open_per_app: usize::MAX,
            open_per_visitor: usize::MAX,
            open_per_tenant: usize::MAX,
            open_global: usize::MAX,
            ws_per_app: usize::MAX,
            ws_per_visitor: usize::MAX,
            ws_per_tenant: usize::MAX,
            ws_global: usize::MAX,
            ..HoldConfig::default()
        },
    );
    let listener = TcpListener::bind(("127.0.0.1", port)).await.expect("bind");
    ruum_gateway::serve(listener, Arc::new(gw))
        .await
        .expect("serve");
}

async fn app(port: u16) {
    let router = axum::Router::new().fallback(|mut req: Request| async move {
        if req.uri().path() == "/both" {
            // Kept unread for as long as the process runs.
            std::mem::forget(std::mem::take(req.body_mut()));
        }
        let line =
            futures::stream::iter([Ok::<_, std::io::Error>(bytes::Bytes::from("data: x\n\n"))]);
        match req.uri().path() {
            "/quiet" => Response::new(Body::from_stream(line.chain(futures::stream::pending()))),
            "/stuck" | "/both" | "/paused" => {
                Response::new(Body::from_stream(futures::stream::repeat_with(|| {
                    Ok::<_, std::io::Error>(bytes::Bytes::from(vec![b'x'; 64 * 1024]))
                })))
            }
            "/upload" => {
                let _unread = req.into_body();
                std::future::pending::<()>().await;
                unreachable!()
            }
            "/speed" => {
                let chunk = bytes::Bytes::from(vec![b'x'; 64 * 1024]);
                let all = futures::stream::repeat(chunk).map(Ok::<_, std::io::Error>);
                Response::new(Body::from_stream(all.take(SPEED_BYTES / (64 * 1024))))
            }
            "/socket" => {
                let upgrade = hyper::upgrade::on(&mut req);
                tokio::spawn(async move {
                    let mut io = hyper_util::rt::TokioIo::new(upgrade.await.expect("an upgrade"));
                    while io.write_all(&[b'x'; 64 * 1024]).await.is_ok() {}
                });
                Response::builder()
                    .status(101)
                    .header("connection", "upgrade")
                    .header("upgrade", "websocket")
                    .body(Body::empty())
                    .expect("an answer")
            }
            _ => Response::new(Body::from("ok")),
        }
    });
    let listener = TcpListener::bind(("127.0.0.1", port)).await.expect("bind");
    axum::serve(listener, router).await.expect("serve");
}

/// One request of `kind`; the returned socket keeps it open.
async fn one(gateway: u16, kind: &str) -> std::io::Result<TcpStream> {
    let mut s = TcpStream::connect(("127.0.0.1", gateway)).await?;
    match kind {
        "idle" => {}
        "upload" | "both" => {
            let head = format!(
                "POST /{kind} HTTP/1.1\r\nHost: {HOST}\r\nContent-Length: 16777216\r\n\r\n"
            );
            s.write_all(head.as_bytes()).await?;
            // As much as the gateway takes.
            let chunk = vec![b'x'; 64 * 1024];
            while let Ok(r) = tokio::time::timeout(Duration::from_secs(1), s.write(&chunk)).await {
                r?;
            }
        }
        _ => {
            let (host, more) = match kind {
                "static" => (STATIC_HOST, String::new()),
                "socket" => (
                    HOST,
                    format!(
                        "Origin: https://{HOST}\r\nConnection: upgrade\r\nUpgrade: websocket\r\n"
                    ),
                ),
                _ => (HOST, String::new()),
            };
            let head = format!("GET /{kind} HTTP/1.1\r\nHost: {host}\r\n{more}\r\n");
            s.write_all(head.as_bytes()).await?;
            let mut b = [0u8; 512];
            if s.read(&mut b).await? == 0
                || !(b.starts_with(b"HTTP/1.1 200") || b.starts_with(b"HTTP/1.1 101"))
            {
                return Err(std::io::Error::other("no answer"));
            }
            if kind == "paused" {
                let (mut b, mut got) = (vec![0u8; 64 * 1024], 0);
                while got < 32 << 20 {
                    got += s.read(&mut b).await?;
                }
            }
        }
    }
    Ok(s)
}

async fn load(kind: &str, gateway: u16, app_port: u16, steps: &[usize]) {
    tokio::spawn(app(app_port));
    tokio::time::sleep(Duration::from_millis(200)).await;
    if kind == "speed" {
        for _ in steps {
            let started = Instant::now();
            let mut s = one(gateway, kind).await.expect("an answer");
            let (mut b, mut got) = (vec![0u8; 1 << 20], 0);
            while got < SPEED_BYTES - 4096 {
                got += s.read(&mut b).await.expect("bytes");
            }
            let rate = got as f64 / started.elapsed().as_secs_f64() / f64::from(1 << 20);
            println!("speed: {rate:.0} MiB/s");
        }
        return;
    }
    let mut open = Vec::new();
    for step in steps {
        while open.len() < *step {
            let n = (step - open.len()).min(64);
            let more = futures::future::join_all((0..n).map(|_| one(gateway, kind))).await;
            for r in more {
                match r {
                    Ok(s) => open.push(s),
                    Err(e) => return println!("{kind}: failed at {} open: {e}", open.len()),
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(8)).await;
        let started = Instant::now();
        let ok = tokio::time::timeout(Duration::from_secs(5), one(gateway, "probe")).await;
        println!(
            "{kind}: {step} open, a new request: {} in {} ms",
            if matches!(ok, Ok(Ok(_))) {
                "ok"
            } else {
                "FAILED"
            },
            started.elapsed().as_millis()
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let port = |i: usize| args[i].parse::<u16>().expect("a port");
    match args.first().map(String::as_str) {
        Some("gateway") => gateway(port(1), port(2)).await,
        Some("load") => {
            let steps: Vec<usize> = args[4..]
                .iter()
                .map(|n| n.parse().expect("a count"))
                .collect();
            load(&args[1], port(2), port(3), &steps).await;
        }
        _ => eprintln!("usage: see the top of examples/open_requests.rs"),
    }
}
