//! The recheck of what stays open: WebSockets and long answers of apps (cards G-1b and LR-3).
//!
//! The access check of a request says nothing about later. So a task ([`watch`]) asks again while
//! the WebSocket or the answer is open, every [`ProxyConfig::ws_recheck`]
//! ([`crate::still_allowed`]: through the caches of at most 3 s, which the feed of changes
//! empties sooner). It does not wait for the visitor or the app, and they do not wait for it: a
//! slow core never holds back a byte.
//!
//! - **A clear "no" ends it at once.** With the feed about 1.5 s after the change; without the feed
//!   at most 3 s (the cache) + 1 s (the recheck) and the time of the answer.
//! - **A core that does not answer ends nothing for a moment** (its rollout, a restart, a slow
//!   second): the last "yes" holds for 70 to 100 % of [`ProxyConfig::recheck_hold`] (7 to 10 s; each
//!   connection draws its own time, so they do not all end in the same second). After that it ends:
//!   fail closed. New requests get the `503` page all the time.
//! - **The worst case of a removed right** is a core that takes the change and then answers nobody:
//!   3 s of the cache + 10 s = 13 s, or 15 s when its last answer took the 5 s that the gateway
//!   waits for one. (Before LR-3 a WebSocket ended after 4 s at a core that refuses connections, and
//!   after up to 14 s at one that takes them and does not answer; a long answer never ended.)
//! - **It counts from the check of the request**, also when the app had to wake first or was asked
//!   twice. What begins more than about 4 s after it (an answer or the `101` of a WebSocket) waits for
//!   one question: a visitor that lost the right meanwhile gets the `403` and nothing of the app.
//! - **A credential that ends is not always a right that ends.** The 60 s token of a calling app says
//!   who may begin a call: the call goes on after it, and over a release of the calling app that
//!   keeps the binding. A revoked binding or scope ends it. A sign-in, a partner key and an agent's
//!   token end with their time ([`crate::check::recheck`] says why).
//! - **The questions are spread.** Each connection has its own beginning and draws each pause anew
//!   (75 to 100 % of `ws_recheck`), so connections that opened together drift apart.
//! - **What it costs.** 1024 open answers of 1024 signed-in people ask the core 307 questions a
//!   second, at most 119 in 100 ms; of anonymous visitors of 16 apps 6 a second
//!   (`measure_recheck_load_at_open_request_cap`). One core with its 10 database connections
//!   answers about as many as the first (`recheck_load.rs` of the testkit). A connection has one
//!   question on its way at a time, and a pause after each answer, so a slow core gets fewer. A
//!   recheck of a calling app keeps its "yes" for the same 3 s as the others.
//!
//! [`ProxyConfig::ws_recheck`]: crate::proxy::ProxyConfig::ws_recheck
//! [`ProxyConfig::recheck_hold`]: crate::proxy::ProxyConfig::recheck_hold

use crate::check::Visitor;
use crate::connections::{Cut, Warning};
use crate::{Access, Gateway, Site};
use axum::body::Body;
use futures::StreamExt;
use http::HeaderMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;

/// How long the first question may take when the last "yes" is already too old to hold (an app that
/// took long to begin its answer): as long as the core client waits.
const FIRST_ANSWER: Duration = Duration::from_secs(5);

/// What the recheck knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    /// Nothing yet.
    New,
    /// Nobody could answer the first question, and the check of the request still holds.
    Held,
    /// The visitor may go on, at the same deployment.
    Same,
    /// The visitor may go on, but the host serves another deployment of the app now.
    Replaced,
    /// The right is gone.
    Denied,
    /// Nobody could say for too long.
    Silent,
}

impl State {
    pub(crate) fn is_end(self) -> bool {
        matches!(self, Self::Denied | Self::Silent)
    }
}

/// A running recheck. It stops when this is dropped.
pub(crate) struct Watch {
    state: watch::Receiver<State>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Watch {
    pub(crate) fn state(&self) -> State {
        *self.state.borrow()
    }

    /// The next change of the state. Cancel safe.
    pub(crate) async fn changed(&mut self) -> State {
        match self.state.changed().await {
            Ok(()) => *self.state.borrow_and_update(),
            // The task is gone without a word: fail closed.
            Err(_) => State::Silent,
        }
    }

    /// Waits until the access ended. Cancel safe.
    async fn ended(&mut self) {
        while !self.state.borrow_and_update().is_end() {
            if self.state.changed().await.is_err() {
                return;
            }
        }
    }
}

/// The time of the next question: a pause after an answer at `from`, or after a question at `from`
/// that nobody answered.
fn next(from: Instant, every: Duration, answered: bool) -> Instant {
    let part = if answered {
        0.75 + 0.25 * rand::random::<f64>()
    } else {
        // Not all at once at a core that comes back.
        1.0 + rand::random::<f64>()
    };
    from + every.mul_f64(part)
}

/// Rechecks the access of `visitor` to `site` from `first` on. `allowed_at`: when the check that the
/// visitor passed began, not when the app was reached. `cut`: what ends with the access when the visitor does not read.
pub(crate) fn watch(
    gw: Arc<Gateway>,
    site: Site,
    headers: HeaderMap,
    visitor: Visitor,
    allowed_at: Instant,
    first: Instant,
    cut: Option<Arc<Cut>>,
) -> Watch {
    let (tell, state) = watch::channel(State::New);
    let hold = gw
        .proxy
        .recheck_hold
        .mul_f64(0.7 + 0.3 * rand::random::<f64>());
    let task = tokio::spawn(async move {
        tokio::time::sleep_until(first).await;
        let mut allowed_at = allowed_at;
        // The first question gets its time, however old the last "yes" is.
        let mut least = Instant::now() + FIRST_ANSWER;
        loop {
            let asked = Instant::now();
            let until = (allowed_at + hold).max(least);
            let ask = crate::still_allowed(&gw, &site, &headers, &visitor);
            let access = tokio::time::timeout_at(until, ask)
                .await
                .unwrap_or(Access::Unavailable);
            let now = Instant::now();
            least = now;
            let found = match access {
                Access::Allowed => State::Same,
                Access::Replaced => State::Replaced,
                Access::Denied => State::Denied,
                Access::Unavailable if now < allowed_at + hold => {
                    tell.send_if_modified(|s| {
                        let new = *s == State::New;
                        if new {
                            *s = State::Held;
                        }
                        new
                    });
                    tokio::time::sleep_until(
                        next(asked, gw.proxy.ws_recheck, false).min(allowed_at + hold),
                    )
                    .await;
                    continue;
                }
                Access::Unavailable => State::Silent,
            };
            tell.send_if_modified(|s| std::mem::replace(s, found) != found);
            if found.is_end() {
                log_end(found);
                if let Some(cut) = &cut {
                    cut.cut();
                }
                return;
            }
            allowed_at = now;
            // From the answer on: a slow core gets a pause too.
            tokio::time::sleep_until(next(now, gw.proxy.ws_recheck, true)).await;
        }
    });
    Watch { state, task }
}

fn log_end(end: State) {
    static WARNING: Warning = Warning::new();
    if end == State::Denied {
        tracing::info!(target: "ruum::gateway", "an open WebSocket or answer lost its access");
    } else if let Some(more) = WARNING.due() {
        tracing::warn!(
            target: "ruum::gateway",
            more,
            "an open WebSocket or answer ended: nobody could say whether it is still allowed"
        );
    }
}

/// `body` until `watch` says that the access ended: then it fails, so the visitor's client sees a
/// broken answer, never a complete one.
pub(crate) fn guarded(body: Body, watch: Watch) -> Body {
    let state = (body.into_data_stream(), watch);
    Body::from_stream(futures::stream::try_unfold(
        state,
        |(mut data, mut watch)| async move {
            tokio::select! {
                biased;
                () = watch.ended() => Err(std::io::Error::other("the access ended")),
                next = data.next() => match next {
                    None => Ok(None),
                    Some(chunk) => {
                        Ok(Some((chunk.map_err(std::io::Error::other)?, (data, watch))))
                    }
                },
            }
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core_api::{CoreApi, CoreError, CoreResult};
    use crate::host::{AppHost, MemoryHostLookup, Resolved};
    use crate::proxy::ProxyConfig;
    use crate::static_files::NoSiteFiles;
    use crate::token::UserTokenSigner;
    use async_trait::async_trait;
    use bytes::Bytes;
    use http::{HeaderValue, Method, header};
    use ruum_core::identity::app_sign_in::AppEnv;
    use ruum_core::identity::app_sign_in::wire::{
        AgentAnswer, AgentRequest, DeploymentInfo, DeploymentQuery, EndSessionRequest,
        PartnerKeyInfo, PartnerKeyQuery, RedeemRequest, RedeemResponse, SessionInfo,
        SessionRequest,
    };
    use ruum_core::{NodeId, TenantId};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use uuid::Uuid;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        Answers,
        /// As a core that refuses connections.
        Fails,
        /// As a core that takes a question and never answers: the client gives up after 5 s.
        Hangs,
    }

    struct StubCore {
        mode: Mutex<Mode>,
        serving: Mutex<bool>,
        roles: Mutex<Vec<String>>,
        questions: AtomicUsize,
    }

    impl StubCore {
        async fn question(&self) -> CoreResult<()> {
            self.questions.fetch_add(1, Ordering::SeqCst);
            let mode = *self.mode.lock().unwrap();
            match mode {
                Mode::Answers => Ok(()),
                Mode::Fails => Err(CoreError("down".into())),
                Mode::Hangs => {
                    tokio::time::sleep(FIRST_ANSWER).await;
                    Err(CoreError("no answer".into()))
                }
            }
        }
    }

    #[async_trait]
    impl CoreApi for StubCore {
        async fn deployment(&self, _: &DeploymentQuery) -> CoreResult<Option<DeploymentInfo>> {
            self.question().await?;
            Ok(Some(DeploymentInfo {
                environment: AppEnv::Live,
                access: "platform".into(),
                public_approved: false,
                public_role: None,
                serving: *self.serving.lock().unwrap(),
                sandbox: true,
                telemetry_mode: "privacy".into(),
                report_widget_enabled: false,
                report_widget_position: "bottom_right".into(),
            }))
        }
        async fn redeem(&self, _: &RedeemRequest) -> CoreResult<Option<RedeemResponse>> {
            Ok(None)
        }
        async fn session(&self, _: &SessionRequest) -> CoreResult<Option<SessionInfo>> {
            self.question().await?;
            Ok(Some(member(&self.roles.lock().unwrap())))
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

    fn member(roles: &[String]) -> SessionInfo {
        SessionInfo {
            sub: "pairwise:p1".into(),
            allowed: true,
            roles: roles.to_vec(),
            admitted: true,
            session_id: None,
        }
    }

    struct Bench {
        gw: Arc<Gateway>,
        core: Arc<StubCore>,
        hosts: Arc<MemoryHostLookup>,
        host: AppHost,
        at: Resolved,
        site: Site,
        headers: HeaderMap,
        visitor: Visitor,
    }

    impl Bench {
        async fn new() -> Self {
            let hosts = Arc::new(MemoryHostLookup::default());
            let core = Arc::new(StubCore {
                mode: Mutex::new(Mode::Answers),
                serving: Mutex::new(true),
                roles: Mutex::new(vec!["member".into()]),
                questions: AtomicUsize::new(0),
            });
            let gw = Arc::new(Gateway::new(
                crate::Config {
                    apps_domain: "ruumapps.localhost".into(),
                    platform_url: "https://ruum.localhost".into(),
                    ui_origin: "https://ruum.localhost".into(),
                },
                hosts.clone(),
                core.clone(),
                UserTokenSigner::generate("https://ruum.localhost"),
                Arc::new(NoSiteFiles),
            ));
            let name = "garden.acme.ruumapps.localhost";
            let host = crate::host::parse(name, "ruumapps.localhost").unwrap();
            let at = Resolved {
                tenant_id: TenantId::new(),
                app_id: NodeId::new(),
                deployment_id: Uuid::now_v7(),
            };
            hosts.set(host.clone(), at);
            let site = crate::site_of(&gw, name, &Method::GET).await.unwrap();
            let mut headers = HeaderMap::new();
            headers.insert(
                header::COOKIE,
                HeaderValue::from_static("__Host-ruum_app=s"),
            );
            Self {
                gw,
                core,
                hosts,
                host,
                at,
                site,
                headers,
                visitor: Visitor::User {
                    info: member(&["member".into()]),
                    session: "s".into(),
                },
            }
        }

        /// The caches count real time, which stands still for a test with a paused clock.
        fn mode(&self, mode: Mode) {
            *self.core.mode.lock().unwrap() = mode;
            self.gw.drop_all();
        }

        fn point_to(&self, at: Resolved) {
            self.hosts.set(self.host.clone(), at);
            self.gw.drop_all();
        }

        async fn access(&self) -> Access {
            self.gw.drop_all();
            crate::still_allowed(&self.gw, &self.site, &self.headers, &self.visitor).await
        }

        fn watch(&self, first: Instant) -> Watch {
            watch(
                self.gw.clone(),
                self.site.clone(),
                self.headers.clone(),
                self.visitor.clone(),
                Instant::now(),
                first,
                None,
            )
        }
    }

    #[tokio::test]
    async fn a_recheck_tells_a_release_a_lost_right_and_a_silent_core_apart() {
        let b = Bench::new().await;
        assert_eq!(b.access().await, Access::Allowed);
        let release = Resolved {
            deployment_id: Uuid::now_v7(),
            ..b.at
        };
        b.point_to(release);
        assert_eq!(b.access().await, Access::Replaced);
        // A release and a lost role: the role decides.
        b.core.roles.lock().unwrap().clear();
        assert_eq!(b.access().await, Access::Denied);
        *b.core.roles.lock().unwrap() = vec!["member".into()];
        for other in [
            Resolved {
                app_id: NodeId::new(),
                ..b.at
            },
            Resolved {
                tenant_id: TenantId::new(),
                ..b.at
            },
        ] {
            b.point_to(other);
            assert_eq!(b.access().await, Access::Denied);
        }
        b.hosts.remove(&b.host);
        assert_eq!(b.access().await, Access::Denied);
        b.point_to(b.at);
        *b.core.serving.lock().unwrap() = false;
        assert_eq!(b.access().await, Access::Denied);
        *b.core.serving.lock().unwrap() = true;
        b.mode(Mode::Fails);
        assert_eq!(b.access().await, Access::Unavailable);
        b.mode(Mode::Answers);
        assert_eq!(b.access().await, Access::Allowed);
    }

    /// A core that is away for a moment ends nothing, also when it is away again and again.
    #[tokio::test(start_paused = true)]
    async fn a_short_silence_ends_nothing() {
        let b = Bench::new().await;
        let watches: Vec<_> = (0..100).map(|_| b.watch(Instant::now())).collect();
        for mode in [Mode::Fails, Mode::Hangs, Mode::Fails] {
            tokio::time::sleep(Duration::from_secs(10)).await;
            b.mode(mode);
            tokio::time::sleep(Duration::from_millis(4500)).await;
            b.mode(Mode::Answers);
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
        for w in &watches {
            assert_eq!(*w.state.borrow(), State::Same);
        }
    }

    /// A core that stays away ends everything 7 to 10 s after the last "yes", not all at once.
    #[tokio::test(start_paused = true)]
    async fn a_long_silence_ends_everything_spread_over_time() {
        for silent in [Mode::Fails, Mode::Hangs] {
            let b = Bench::new().await;
            let watches: Vec<_> = (0..300).map(|_| b.watch(Instant::now())).collect();
            tokio::time::sleep(Duration::from_secs(20)).await;
            b.mode(silent);
            let from = Instant::now();
            let ends = watches.into_iter().map(|mut w| async move {
                w.ended().await;
                assert_eq!(*w.state.borrow(), State::Silent);
                from.elapsed()
            });
            let mut ends = futures::future::join_all(ends).await;
            ends.sort();
            // The last "yes" is up to one pause older than the silence.
            assert!(ends[0] >= Duration::from_secs(6), "{:?}", ends[0]);
            assert!(
                ends[299] <= Duration::from_millis(10_010),
                "{:?}",
                ends[299]
            );
            for second in ends.chunk_by(|a, b| a.as_secs() == b.as_secs()) {
                assert!(second.len() < 200, "{} in one second", second.len());
            }
        }
    }

    /// A clear "no" ends at once, also as the first word after a silence.
    #[tokio::test(start_paused = true)]
    async fn a_clear_no_ends_at_once() {
        for silence in [Duration::ZERO, Duration::from_secs(4)] {
            let b = Bench::new().await;
            let mut w = b.watch(Instant::now());
            assert_eq!(w.changed().await, State::Same);
            b.core.roles.lock().unwrap().clear();
            b.mode(Mode::Fails);
            tokio::time::sleep(silence).await;
            assert_eq!(*w.state.borrow(), State::Same);
            b.mode(Mode::Answers);
            let from = Instant::now();
            assert_eq!(w.changed().await, State::Denied);
            assert!(from.elapsed() <= Duration::from_secs(2));
        }
    }

    /// The first question has its time when the check of the request is long ago; without an answer
    /// it ends.
    #[tokio::test(start_paused = true)]
    async fn an_old_yes_does_not_hold() {
        let b = Bench::new().await;
        let old = Instant::now();
        tokio::time::sleep(Duration::from_secs(60)).await;
        let from = |allowed_at| {
            watch(
                b.gw.clone(),
                b.site.clone(),
                b.headers.clone(),
                b.visitor.clone(),
                allowed_at,
                old,
                None,
            )
        };
        assert_eq!(from(old).changed().await, State::Same);
        b.mode(Mode::Fails);
        assert_eq!(from(old).changed().await, State::Silent);
        assert_eq!(from(Instant::now()).changed().await, State::Held);
        b.mode(Mode::Hangs);
        let asked = Instant::now();
        assert_eq!(from(old).changed().await, State::Silent);
        assert_eq!(asked.elapsed().as_secs(), FIRST_ANSWER.as_secs());
    }

    /// A short answer asks nothing. A long one goes on without a pause while the core hangs, and
    /// over a release, and fails when the right is gone.
    #[tokio::test(start_paused = true)]
    async fn an_answer_flows_until_the_right_is_gone() {
        let b = Bench::new().await;
        let after = ProxyConfig::default().answer_recheck_after;
        let before = b.core.questions.load(Ordering::SeqCst);
        b.gw.drop_all();
        let short = guarded(Body::from("ok"), b.watch(Instant::now() + after));
        let short = axum::body::to_bytes(short, 10).await.unwrap();
        assert_eq!(&short[..], b"ok");
        tokio::time::sleep(after * 2).await;
        assert_eq!(b.core.questions.load(Ordering::SeqCst), before);

        let ticks = futures::stream::unfold((), |()| async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            Some((Ok::<_, std::io::Error>(Bytes::from("x")), ()))
        });
        let long = guarded(Body::from_stream(ticks), b.watch(Instant::now() + after));
        let mut long = long.into_data_stream();
        let mut flows = async |seconds: u64| {
            for _ in 0..seconds * 10 {
                let from = Instant::now();
                assert!(long.next().await.unwrap().is_ok());
                assert!(from.elapsed() <= Duration::from_millis(110));
            }
        };
        flows(6).await;
        assert!(b.core.questions.load(Ordering::SeqCst) > before);
        b.mode(Mode::Hangs);
        flows(4).await;
        b.mode(Mode::Answers);
        flows(12).await;
        let ticks = futures::stream::pending::<Result<Bytes, std::io::Error>>();
        let long = guarded(Body::from_stream(ticks), b.watch(Instant::now() + after));
        let mut long = long.into_data_stream();
        b.point_to(Resolved {
            deployment_id: Uuid::now_v7(),
            ..b.at
        });
        let quiet = tokio::time::timeout(Duration::from_secs(30), long.next()).await;
        assert!(quiet.is_err(), "a release cut the answer");
        b.core.roles.lock().unwrap().clear();
        b.gw.drop_all();
        let from = Instant::now();
        assert!(long.next().await.unwrap().is_err());
        assert!(from.elapsed() <= Duration::from_secs(1));
    }

    #[test]
    fn pauses_are_drawn_and_never_longer_than_agreed() {
        let (at, every) = (Instant::now(), Duration::from_secs(1));
        let pauses: Vec<_> = (0..1000).map(|_| next(at, every, true) - at).collect();
        assert!(pauses.iter().all(|p| *p >= every * 3 / 4 && *p <= every));
        assert!(pauses.iter().min().unwrap().as_millis() < 800);
        assert!(pauses.iter().max().unwrap().as_millis() > 950);
        let after_silence = next(at, every, false) - at;
        assert!(after_silence >= every && after_silence <= every * 2);
    }
}
