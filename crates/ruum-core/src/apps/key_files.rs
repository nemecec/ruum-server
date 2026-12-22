//! Public key sets that are read again from their files while a process runs (card RT-SEC,
//! backlog T-276): the runtime API's two sets (`ruum_runtime_api::keys`) and the workload key set
//! that `ruum-server` accepts next to its own key
//! ([`crate::apps::workload_tokens::WorkloadTokenIssuer::with_published`]).
//!
//! A file that cannot be read, is not JSON or has no usable key changes nothing: the last good
//! set stays (fail safe: a broken ConfigMap never empties a set). The log names `kid`s only,
//! never a key.

use crate::apps::runtime_tokens::KeySet;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

/// How often the key set files are read again.
pub const RELOAD_EVERY: Duration = Duration::from_secs(10);

/// How often the line "the key sets are loaded" comes again without a change. The platform step
/// reads the last 15 minutes of the log only, so a rotation that is run again later (the set was
/// published and loaded long ago) still finds the line.
pub const LOG_EVERY: Duration = Duration::from_secs(5 * 60);

/// Whether the reload task logs the loaded sets now: at a change, and every [`LOG_EVERY`].
fn log_due(changed: bool, since_last: Duration) -> bool {
    changed || since_last >= LOG_EVERY
}

/// A key set that can be replaced while the runtime API runs.
pub struct SharedKeys {
    inner: RwLock<Arc<KeySet>>,
}

impl SharedKeys {
    pub fn new(keys: KeySet) -> Self {
        Self {
            inner: RwLock::new(Arc::new(keys)),
        }
    }

    /// The set now.
    pub fn get(&self) -> Arc<KeySet> {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Replaces the set.
    pub fn set(&self, keys: KeySet) {
        *self.inner.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(keys);
    }

    /// The `kid`s of the set now (for the log).
    pub fn kids(&self) -> Vec<String> {
        self.get().kids()
    }
}

impl std::fmt::Debug for SharedKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedKeys")
            .field("kids", &self.kids())
            .finish()
    }
}

/// One key set file and the text of its last good read.
pub struct KeyFile {
    path: PathBuf,
    last: Option<String>,
}

/// What [`KeyFile::reload`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reload {
    /// The file did not change.
    Same,
    /// The file changed and its set is now in use.
    Changed,
    /// The file cannot be used; the last good set stays.
    Kept(String),
}

impl KeyFile {
    /// A file whose set `keys` holds now (read at the start).
    pub fn new(path: PathBuf) -> Self {
        Self { path, last: None }
    }

    /// The set of the file, read for the first time (the start: an error stops the start).
    pub fn load(&mut self) -> Result<KeySet, String> {
        let text = read(&self.path)?;
        let keys = KeySet::from_text(&text, &self.path)?;
        self.last = Some(text);
        Ok(keys)
    }

    /// Reads the file again and puts its set into `keys` when it changed and is good.
    pub fn reload(&mut self, keys: &SharedKeys) -> Reload {
        let text = match read(&self.path) {
            Ok(t) => t,
            Err(e) => return Reload::Kept(e),
        };
        if self.last.as_deref() == Some(text.as_str()) {
            return Reload::Same;
        }
        match KeySet::from_text(&text, &self.path) {
            Ok(set) => {
                keys.set(set);
                self.last = Some(text);
                Reload::Changed
            }
            Err(e) => Reload::Kept(e),
        }
    }
}

fn read(path: &std::path::Path) -> Result<String, String> {
    std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {}", path.display(), e.kind()))
}

/// Reads the files again every `every` while the process runs and puts each changed set into its
/// [`SharedKeys`]. Calls `on_loaded` after a change, and every [`LOG_EVERY`] without one: it
/// writes the line "the key sets are loaded" that the platform step waits for
/// (`deploy/staging/k8s/apply.sh`). The caller logs the sets at the start itself.
pub fn spawn_reload(
    mut files: Vec<(Arc<SharedKeys>, KeyFile)>,
    every: Duration,
    on_loaded: impl Fn() + Send + 'static,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await;
        // A file that cannot be used is logged once per change of its error, not every tick.
        let mut kept: Vec<Option<String>> = vec![None; files.len()];
        let mut logged = tokio::time::Instant::now();
        loop {
            tick.tick().await;
            let mut changed = false;
            for ((keys, file), kept) in files.iter_mut().zip(&mut kept) {
                match file.reload(keys) {
                    Reload::Same => *kept = None,
                    Reload::Changed => {
                        changed = true;
                        *kept = None;
                    }
                    Reload::Kept(e) => {
                        if kept.as_deref() != Some(e.as_str()) {
                            tracing::warn!(
                                target: "ruum::keys",
                                error = %e,
                                "a key set file cannot be used; the last good key set stays"
                            );
                            *kept = Some(e);
                        }
                    }
                }
            }
            if log_due(changed, logged.elapsed()) {
                on_loaded();
                logged = tokio::time::Instant::now();
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The loaded sets are logged at a change and again within the 15 minutes that the platform
    /// step reads (`deploy/staging/k8s/apply.sh`), so a rotation can be run again at any time.
    #[test]
    fn the_loaded_sets_are_logged_again() {
        assert!(log_due(true, Duration::ZERO));
        assert!(!log_due(false, LOG_EVERY - Duration::from_secs(1)));
        assert!(log_due(false, LOG_EVERY));
        assert!(LOG_EVERY * 2 + RELOAD_EVERY < Duration::from_secs(15 * 60));
    }
}
