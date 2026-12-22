//! The time of a request's body on its way to the app (card GATEWAY-3).
//!
//! [`crate::proxy::ProxyConfig::first_byte`] is the app's time, so it must not run while the
//! visitor still sends: 12 MiB over 1 Mbit/s take longer. An [`Upload`] knows whose turn it is:
//!
//! - **the visitor's**, while the app waits for more of the body. A pause longer than
//!   [`Limits::idle`], or a body that has not ended after [`Limits::total`], ends the request
//!   (`408`);
//! - **the app's**, from the moment the body has ended, and also while the app does not take what
//!   has arrived. [`Upload::app_is_late`] ends after that time (`504`).
//!
//! Once the answer began, the two may talk for as long as they like (an app that streams both
//! ways): only a pause of [`Limits::idle_after_answer`] ends the body. A pause that the answer began in
//! counts from the answer.

use axum::body::Body;
use futures::StreamExt as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;

/// The limits of a request's body.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub bytes: u64,
    /// The longest pause of the visitor before the answer begins.
    pub idle: Duration,
    /// The longest time of the whole body before the answer begins.
    pub total: Duration,
    /// The longest pause of the visitor after that.
    pub idle_after_answer: Duration,
}

#[derive(Clone, Copy, Debug)]
enum Turn {
    Visitor,
    /// The app's, since then.
    App(Instant),
}

#[derive(Default)]
struct State {
    over: AtomicBool,
    late: AtomicBool,
    /// When the answer began.
    answered: OnceLock<Instant>,
}

/// The body of a request that is being sent to an app.
pub(crate) struct Upload {
    turn: watch::Receiver<Turn>,
    state: Arc<State>,
}

impl Upload {
    /// A request without a body: it is the app's turn from now on.
    pub(crate) fn none() -> Self {
        Self {
            turn: watch::channel(Turn::App(Instant::now())).1,
            state: Arc::default(),
        }
    }

    /// `body` with `limits`, and what is known about it.
    pub(crate) fn of(body: Body, limits: Limits) -> (Body, Self) {
        let started = Instant::now();
        let (sender, turn) = watch::channel(Turn::App(started));
        let state = Arc::<State>::default();
        let upload = Self {
            turn,
            state: state.clone(),
        };
        let stream = futures::stream::try_unfold(
            (body.into_data_stream(), 0u64, sender),
            move |(mut data, seen, sender)| {
                let state = state.clone();
                async move {
                    sender.send_replace(Turn::Visitor);
                    let next = next_chunk(&mut data, limits, started, &state).await;
                    sender.send_replace(Turn::App(Instant::now()));
                    let Some(chunk) = next? else {
                        return Ok(None);
                    };
                    let seen = seen + chunk.len() as u64;
                    if seen > limits.bytes {
                        state.over.store(true, Ordering::SeqCst);
                        return Err(std::io::Error::other("the body is over the limit"));
                    }
                    Ok(Some((chunk, (data, seen, sender))))
                }
            },
        );
        (Body::from_stream(stream), upload)
    }

    /// Ends when it has been the app's turn for `limit`.
    pub(crate) async fn app_is_late(&mut self, limit: Duration) {
        loop {
            let since = match *self.turn.borrow_and_update() {
                Turn::App(since) => Some(since),
                Turn::Visitor => None,
            };
            tokio::select! {
                changed = self.turn.changed() => if changed.is_err() {
                    // Nobody reads the body any more: it ended, or the app wants no more of it.
                    tokio::time::sleep_until(since.unwrap_or_else(Instant::now) + limit).await;
                    return;
                },
                () = tokio::time::sleep_until(since.unwrap_or_else(Instant::now) + limit),
                    if since.is_some() => return,
            }
        }
    }

    /// The app's answer began.
    pub(crate) fn answered(&self) {
        let _ = self.state.answered.set(Instant::now());
    }

    /// Whether the body was cut because it is over [`Limits::bytes`].
    pub(crate) fn over(&self) -> bool {
        self.state.over.load(Ordering::SeqCst)
    }

    /// Whether the body was cut because the visitor took too long.
    pub(crate) fn late(&self) -> bool {
        self.state.late.load(Ordering::SeqCst)
    }
}

async fn next_chunk(
    data: &mut axum::body::BodyDataStream,
    limits: Limits,
    started: Instant,
    state: &State,
) -> std::io::Result<Option<bytes::Bytes>> {
    let since = Instant::now();
    loop {
        let answered = state.answered.get().copied();
        let until = match answered {
            Some(answered) => since.max(answered) + limits.idle_after_answer,
            None => (since + limits.idle).min(started + limits.total),
        };
        match tokio::time::timeout_at(until, data.next()).await {
            Ok(next) => return next.transpose().map_err(std::io::Error::other),
            // The answer began during this pause: the longer limit counts.
            Err(_) if answered.is_none() && state.answered.get().is_some() => {}
            Err(_) => {
                state.late.store(true, Ordering::SeqCst);
                return Err(std::io::Error::other("the body took too long"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);
    const LIMITS: Limits = Limits {
        bytes: 100,
        idle: Duration::from_secs(30),
        total: Duration::from_secs(600),
        idle_after_answer: Duration::from_secs(300),
    };

    /// A body of `chunks` bytes, one each `pause`, that ends after the last.
    fn drip(chunks: usize, pause: Duration) -> Body {
        Body::from_stream(futures::stream::unfold(0, move |n| async move {
            if n == chunks {
                return None;
            }
            tokio::time::sleep(pause).await;
            Some((Ok::<_, std::io::Error>("x"), n + 1))
        }))
    }

    async fn read(body: Body) -> Result<usize, axum::Error> {
        axum::body::to_bytes(body, usize::MAX)
            .await
            .map(|b| b.len())
    }

    #[tokio::test(start_paused = true)]
    async fn the_apps_time_starts_when_the_body_has_ended() {
        let start = Instant::now();
        let (body, mut upload) = Upload::of(drip(20, 10 * S), LIMITS);
        let reader = tokio::spawn(read(body));
        upload.app_is_late(60 * S).await;
        assert_eq!(start.elapsed().as_secs(), 260);
        assert_eq!(reader.await.unwrap().unwrap(), 20);
        assert!(!upload.late() && !upload.over());
        // Without a body it starts at once.
        let start = Instant::now();
        Upload::none().app_is_late(60 * S).await;
        assert_eq!(start.elapsed().as_secs(), 60);
    }

    #[tokio::test(start_paused = true)]
    async fn an_app_that_takes_no_more_is_late() {
        let start = Instant::now();
        let (body, mut upload) = Upload::of(drip(20, S), LIMITS);
        let mut data = body.into_data_stream();
        data.next().await.unwrap().unwrap();
        upload.app_is_late(60 * S).await;
        assert_eq!(start.elapsed().as_secs(), 61);
        drop(data);
    }

    #[tokio::test(start_paused = true)]
    async fn a_visitor_has_a_pause_and_a_total() {
        let start = Instant::now();
        let (body, upload) = Upload::of(drip(20, 31 * S), LIMITS);
        assert!(read(body).await.is_err() && upload.late());
        assert_eq!(start.elapsed().as_secs(), 30);
        let start = Instant::now();
        let (body, upload) = Upload::of(drip(99, 20 * S), LIMITS);
        assert!(read(body).await.is_err() && upload.late());
        assert_eq!(start.elapsed().as_secs(), 600);
        let (body, upload) = Upload::of(drip(101, S), LIMITS);
        assert!(read(body).await.is_err() && upload.over() && !upload.late());
    }

    #[tokio::test(start_paused = true)]
    async fn after_the_answer_began_only_a_long_pause_ends_the_body() {
        let (body, upload) = Upload::of(drip(9, 299 * S), LIMITS);
        let reader = tokio::spawn(read(body));
        tokio::time::sleep(S).await;
        upload.answered();
        assert_eq!(reader.await.unwrap().unwrap(), 9);
        // The pause that the answer began in counts from the answer.
        for (pause, whole) in [(319, true), (321, false)] {
            let (body, upload) = Upload::of(drip(1, pause * S), LIMITS);
            let reader = tokio::spawn(read(body));
            tokio::time::sleep(20 * S).await;
            upload.answered();
            assert_eq!(reader.await.unwrap().is_ok(), whole, "{pause}");
        }
        let (body, upload) = Upload::of(drip(9, 301 * S), LIMITS);
        upload.answered();
        assert!(read(body).await.is_err() && upload.late());
    }
}
