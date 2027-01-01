//! What the processes of the platform share at their start and their end (`ruum-server`, the app
//! gateway, the runtime API): one strict way to read a setting, and the stop signal.

use std::ffi::OsString;
use tokio::sync::watch;

/// A setting: its trimmed value, or `None` when it is not set. A setting that is set but empty, or
/// that is not text, is an error with its name and never its value: it stands for a mistake (a
/// Secret without its key, a variable that did not expand), so it never counts as "not set".
pub fn setting(name: &str) -> Result<Option<String>, String> {
    setting_of(name, std::env::var_os(name))
}

/// [`setting`] of a given value.
pub fn setting_of(name: &str, value: Option<OsString>) -> Result<Option<String>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let text = value
        .into_string()
        .map_err(|_| format!("{name} cannot be read: it is not UTF-8 text"))?;
    match text.trim() {
        "" => Err(format!(
            "{name} is set but empty; set a value, or do not set it"
        )),
        v => Ok(Some(v.to_owned())),
    }
}

/// A stop signal that many parts can wait on.
#[derive(Clone)]
pub struct Stop(Option<watch::Receiver<bool>>);

/// The sending side of [`Stop`].
pub struct StopHandle(watch::Sender<bool>);

/// A stop signal and its handle.
pub fn stop_pair() -> (StopHandle, Stop) {
    let (tx, rx) = watch::channel(false);
    (StopHandle(tx), Stop(Some(rx)))
}

impl StopHandle {
    pub fn stop(&self) {
        let _ = self.0.send(true);
    }
}

impl Stop {
    /// A signal that never comes.
    pub fn never() -> Self {
        Self(None)
    }

    /// Whether the signal came.
    pub fn is_stopped(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|rx| *rx.borrow() || rx.has_changed().is_err())
    }

    /// Resolves once [`StopHandle::stop`] was called (or the handle is gone).
    pub async fn stopped(self) {
        match self.0 {
            Some(mut rx) => {
                let _ = rx.wait_for(|stopped| *stopped).await;
            }
            None => std::future::pending().await,
        }
    }
}

/// Resolves on SIGTERM or SIGINT (Ctrl-C).
pub async fn signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "no SIGTERM handler; only Ctrl-C stops this process");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// The [`Stop`] of [`signal`]: from now on the process does not end at the signal by itself.
pub fn stop_on_signal() -> Stop {
    let (handle, stop) = stop_pair();
    tokio::spawn(async move {
        signal().await;
        tracing::info!("the stop signal came: no new work; what runs gets a bounded time");
        handle.stop();
    });
    stop
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setting_that_is_set_has_a_value() {
        let read = |v: Option<&str>| setting_of("X_LIST", v.map(OsString::from));
        assert_eq!(read(None), Ok(None));
        assert_eq!(read(Some(" a b ")), Ok(Some("a b".to_owned())));
        for empty in ["", " ", "\n\t"] {
            let e = read(Some(empty)).unwrap_err();
            assert!(e.starts_with("X_LIST is set but empty"), "{e}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_setting_that_is_no_text_is_an_error_without_its_value() {
        use std::os::unix::ffi::OsStringExt as _;
        let e = setting_of("X_LIST", Some(OsString::from_vec(b"secret\xff".to_vec()))).unwrap_err();
        assert!(e.starts_with("X_LIST cannot be read"), "{e}");
        assert!(!e.contains("secret"), "{e}");
    }

    #[tokio::test]
    async fn the_stop_reaches_every_clone() {
        let (handle, stop) = stop_pair();
        let other = stop.clone();
        assert!(!stop.is_stopped() && !Stop::never().is_stopped());
        handle.stop();
        assert!(stop.is_stopped());
        other.stopped().await;
    }
}
