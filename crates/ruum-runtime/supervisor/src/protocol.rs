//! The launch data of one run and the token answer: what a driver gives the supervisor.
//!
//! - Docker: the driver writes [`Launch`] as JSON to the container's standard input and closes
//!   it (`OpenStdin`, `StdinOnce`); the supervisor reads it before the app starts.
//! - Kubernetes: the server answers [`Launch`] at `POST /v1/launch` and [`TokenAnswer`] at
//!   `POST /v1/token` of its supervisor listener, to a pod that presents its projected service
//!   account token ([`IDENTITY_FILE`]).
//!
//! Neither type has a `Debug` that shows a value.

use crate::redact::{
    MAX_KEPT_TOKENS, MAX_SECRET_TOTAL_BYTES, MAX_SECRET_VALUE_BYTES, MAX_SECRET_VALUES,
};
use serde::{Deserialize, Serialize};
use std::fmt;

/// The header of `POST /v1/token` that carries [`Launch::token_key`] (card RT-TOKEN).
pub const TOKEN_KEY_HEADER: &str = "ruum-token-key";
/// The length of [`Launch::token_key`]: 32 random bytes as hex.
pub const TOKEN_KEY_LEN: usize = 64;

/// The version of [`Launch`] and [`TokenAnswer`]. A supervisor refuses another one.
pub const LAUNCH_VERSION: u32 = 1;

/// Where the supervisor binary is inside the sandbox (both drivers).
pub const SUPERVISOR_PATH: &str = "/ruum/bin/ruum-supervisor";
/// The folder of [`SUPERVISOR_PATH`] (the read-only `ruum-bin` volume on Kubernetes).
pub const SUPERVISOR_DIR: &str = "/ruum/bin";
/// The projected service account token of a Kubernetes sandbox (audience `ruum-supervisor`).
pub const IDENTITY_FILE: &str = "/ruum/id/token";
/// The folder of [`IDENTITY_FILE`] (the projected volume).
pub const IDENTITY_DIR: &str = "/ruum/id";
/// The file the kubelet reads the termination message from. The supervisor empties it when the
/// app ends (the app could have written a value there).
pub const TERMINATION_LOG: &str = "/dev/termination-log";
/// The exit code of a run whose launch failed (no data, a refused credential, data over the
/// limits). The supervisor prints one line that names no value.
pub const EXIT_LAUNCH_FAILED: i32 = 125;
/// The exit code when the app's command did not start (not found, not executable).
pub const EXIT_NOT_STARTED: i32 = 127;
/// The longest line the supervisor lets out (the drivers' cap): a longer one is cut by the
/// redactor before its check.
pub const MAX_LINE_BYTES: usize = 16 * 1024;
/// The most entries of [`Launch::redact`]: the secret limit plus the kept tokens, the same
/// allowance as the check of all values together. A spec has at most `MAX_SECRET_VALUES` values
/// (its current token among them); after rotations the driver adds up to `MAX_KEPT_TOKENS - 1`
/// earlier tokens, which stay valid until they expire, so a lower cap would leave one out (Kimi
/// re-check of I6-20 in run 16, defect 3).
pub const MAX_REDACT: usize = MAX_SECRET_VALUES + MAX_KEPT_TOKENS;
/// One more value of a launch than the secret limit and the kept tokens. A launch adds two values to
/// a spec's own: the egress proxy's address with the run's credential (the same in every proxy
/// variable) and that credential alone (card EGRESS-1). The largest spec with every earlier token
/// leaves one place free (its current token is among its values), so this is the other one.
pub const EXTRA_VALUES: usize = 1;
/// The largest launch answer the supervisor reads (values, tokens and the command, as JSON).
pub const MAX_LAUNCH_BYTES: usize = 2 * 1024 * 1024;
/// The least [`Launch::file_size_limit`]: the supervisor's own writes (the token file, at most
/// 16 KiB) are under the same limit.
pub const MIN_FILE_SIZE_LIMIT: u64 = 1024 * 1024;
/// The file size limit on Kubernetes when the launch answer names none (a server of the release
/// before [`Launch::file_size_limit`], during a rolling update or after a rollback): 256 MiB, the
/// default disk limit of an app (Kimi review of SBX-2, finding 1).
pub const DEFAULT_FILE_SIZE_LIMIT: u64 = 256 * 1024 * 1024;
/// The file of the gateway's public app-token keys, next to the token file (card APP-KEYS).
pub const APP_JWKS_NAME: &str = "app-jwks.json";
/// The variable the supervisor sets for the app when it wrote that file.
pub const APP_JWKS_ENV: &str = concat!("RUUM_", "APP_JWKS_FILE");
/// The largest key set the supervisor writes: what the SDK reads.
pub const MAX_APP_JWKS_BYTES: usize = 64 * 1024;
/// The file of the public CA certificate of the database pooler, next to the token file (card
/// DATA-STG).
pub const DB_CA_NAME: &str = "db-ca.crt";
/// The largest CA file the supervisor writes.
pub const MAX_DB_CA_BYTES: usize = 16 * 1024;
/// The most arguments of the app's command, and their bytes in all.
pub const MAX_ARGS: usize = 4096;
pub const MAX_ARG_BYTES: usize = 256 * 1024;

/// The launch data of one run.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Launch {
    pub v: u32,
    /// The app's command: the image's entrypoint, then the spec's command or the image's `Cmd`.
    pub argv: Vec<String>,
    /// The secret environment values (name, value). The plain ones are in the container's own
    /// environment.
    pub env: Vec<(String, String)>,
    /// More values to redact that the app does not get: the previous secret values and the
    /// earlier workload tokens.
    #[serde(default)]
    pub redact: Vec<String>,
    /// The current workload token. Kubernetes: the supervisor writes it to the token file and
    /// redacts it. Docker: `None` (the driver writes the token file; the supervisor reads it).
    #[serde(default)]
    pub token: Option<String>,
    /// `RLIMIT_NPROC` for the app (Kubernetes, where gVisor counts per sandbox). `None`: no limit
    /// from the supervisor (the Docker driver keeps the engine's `pids-limit`).
    #[serde(default)]
    pub pids_limit: Option<u64>,
    /// `RLIMIT_FSIZE` for the app (Kubernetes; card SBX-2, finding S-1): the largest file it may
    /// write, in bytes. The kubelet mounts [`TERMINATION_LOG`] writable from the node's disk with
    /// no size limit and does not count it as the pod's storage, so without this limit one app
    /// can fill the node's disk. `None`: no limit from the supervisor with Docker (whose
    /// sandboxes have no writable path on a disk), and [`DEFAULT_FILE_SIZE_LIMIT`] on Kubernetes
    /// (a server of an earlier release).
    #[serde(default)]
    pub file_size_limit: Option<u64>,
    /// How often the supervisor asks for the current token (Kubernetes), in seconds.
    #[serde(default)]
    pub token_poll_secs: Option<u64>,
    /// The run's token key (Kubernetes; card RT-TOKEN, independent Kimi review finding 1): the
    /// supervisor sends it with each token request ([`TOKEN_KEY_HEADER`]) and keeps it in its
    /// own memory (non-dumpable), never in the app's environment or files. Only a request with
    /// the key gets a token, so a new token reaches the supervisor's redactors before the app
    /// can read it. `None` from a server of an earlier release.
    #[serde(default)]
    pub token_key: Option<String>,
    /// The gateway's public app-token key set (Kubernetes; card APP-KEYS): the supervisor writes
    /// it next to the token file ([`APP_JWKS_NAME`]) and sets [`APP_JWKS_ENV`]. Public, so it is
    /// not redacted. `None` from a server of an earlier release or without the keys: no file, no
    /// variable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_jwks: Option<String>,
    /// What the app must find in a visitor's token (Kubernetes; card APP-ENV): the platform's
    /// variables (name, value) for this run, over every other one. Public, so they are not
    /// redacted: a redacted `live` would spoil the app's logs. Empty from a server of an earlier
    /// release; a supervisor of an earlier release leaves them out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub visitor_env: Vec<(String, String)>,
    /// The CA certificate (PEM, public) that the app checks the database pooler with (Kubernetes;
    /// card DATA-STG): the supervisor writes it next to the token file ([`DB_CA_NAME`]), where the
    /// URL of a database binding names it. Only for a sandbox with the pooler route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_ca: Option<String>,
}

impl fmt::Debug for Launch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Launch")
            .field("v", &self.v)
            .field("args", &self.argv.len())
            .field(
                "env",
                &self.env.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            )
            .field("redact", &self.redact.len())
            .field("token", &self.token.as_ref().map(|_| "<hidden>"))
            .field("pids_limit", &self.pids_limit)
            .field("file_size_limit", &self.file_size_limit)
            .field("token_key", &self.token_key.as_ref().map(|_| "<hidden>"))
            .finish()
    }
}

/// The answer of `POST /v1/token`: the current workload token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenAnswer {
    pub v: u32,
    pub token: String,
    /// The public app-token key set of now (card APP-KEYS); the supervisor writes the file again
    /// when it changed. `None` leaves the file as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_jwks: Option<String>,
}

impl fmt::Debug for TokenAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenAnswer")
            .field("v", &self.v)
            .finish_non_exhaustive()
    }
}

/// Whether `name` is an environment name the spec allows (`[A-Za-z_][A-Za-z0-9_]*`).
pub fn env_name_ok(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Whether `key` has the shape of a token key ([`TOKEN_KEY_LEN`] lowercase hex digits).
pub fn token_key_ok(key: &str) -> bool {
    key.len() == TOKEN_KEY_LEN && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether `text` may be written as the key set file (the content is the server's).
pub fn app_jwks_ok(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_APP_JWKS_BYTES
}

/// Checks one value to redact against the redactor's limit.
fn value_ok(v: &str) -> Result<(), String> {
    if v.len() > MAX_SECRET_VALUE_BYTES {
        return Err(format!(
            "a value is longer than {MAX_SECRET_VALUE_BYTES} bytes"
        ));
    }
    if v.contains('\0') {
        return Err("a value holds a NUL byte".to_owned());
    }
    Ok(())
}

impl Launch {
    /// Every value the supervisor redacts: the secret values, the other values and the token.
    /// Empty values are left out.
    pub fn values(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .env
            .iter()
            .map(|(_, v)| v.clone())
            .chain(self.redact.iter().cloned())
            .chain(self.token.iter().cloned())
            .filter(|v| !v.is_empty())
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// The checks before anything starts: the version, a command, environment names, and the
    /// redactor's limits (`ruum-core` `runtime::redact`: at most 256 values, 16 KiB each and
    /// 256 KiB in all, plus at most 16 tokens and [`EXTRA_VALUES`]; [`MAX_REDACT`] entries to
    /// redact). `Err` names
    /// the rule, never a value.
    pub fn check(&self) -> Result<(), String> {
        if self.v != LAUNCH_VERSION {
            return Err(format!(
                "launch data version {} is not {LAUNCH_VERSION}",
                self.v
            ));
        }
        if self.argv.is_empty() || self.argv[0].is_empty() {
            return Err("the launch data has no command".to_owned());
        }
        if self.argv.len() > MAX_ARGS
            || self.argv.iter().map(String::len).sum::<usize>() > MAX_ARG_BYTES
        {
            return Err("the command is too long".to_owned());
        }
        if self.argv.iter().any(|a| a.contains('\0')) {
            return Err("an argument holds a NUL byte".to_owned());
        }
        let mut names = std::collections::HashSet::new();
        for (name, value) in &self.env {
            if !env_name_ok(name) {
                return Err("an environment name is not [A-Za-z_][A-Za-z0-9_]*".to_owned());
            }
            if !names.insert(name.as_str()) {
                return Err("an environment name is given twice".to_owned());
            }
            value_ok(value)?;
        }
        for (name, value) in &self.visitor_env {
            if !env_name_ok(name) {
                return Err("a platform variable's name is not [A-Za-z_][A-Za-z0-9_]*".to_owned());
            }
            value_ok(value)?;
        }
        for v in self.redact.iter().chain(self.token.iter()) {
            value_ok(v)?;
        }
        if self.redact.len() > MAX_REDACT {
            return Err("too many values to redact".to_owned());
        }
        let values = self.values();
        if values.len() > MAX_SECRET_VALUES + MAX_KEPT_TOKENS + EXTRA_VALUES {
            return Err(format!(
                "at most {MAX_SECRET_VALUES} values and {MAX_KEPT_TOKENS} tokens"
            ));
        }
        let total: usize = values.iter().map(String::len).sum();
        if total > MAX_SECRET_TOTAL_BYTES + MAX_KEPT_TOKENS * MAX_SECRET_VALUE_BYTES {
            return Err("the values are too large together".to_owned());
        }
        if self.token_key.as_ref().is_some_and(|k| !token_key_ok(k)) {
            return Err(format!(
                "the token key is not {TOKEN_KEY_LEN} lowercase hex digits"
            ));
        }
        if self.app_jwks.as_ref().is_some_and(|k| !app_jwks_ok(k)) {
            return Err("the app key set is empty or too large".to_owned());
        }
        if self
            .db_ca
            .as_ref()
            .is_some_and(|c| c.is_empty() || c.len() > MAX_DB_CA_BYTES)
        {
            return Err("the CA of the database pooler is empty or too large".to_owned());
        }
        if self.pids_limit.is_some_and(|p| p < 8) {
            return Err("a PID limit below 8 cannot run the supervisor".to_owned());
        }
        if self
            .file_size_limit
            .is_some_and(|n| n < MIN_FILE_SIZE_LIMIT)
        {
            return Err(format!(
                "a file size limit below {MIN_FILE_SIZE_LIMIT} bytes cannot run the supervisor"
            ));
        }
        Ok(())
    }
}

impl TokenAnswer {
    pub fn check(&self) -> Result<(), String> {
        if self.v != LAUNCH_VERSION {
            return Err(format!(
                "token answer version {} is not {LAUNCH_VERSION}",
                self.v
            ));
        }
        if self.token.is_empty() {
            return Err("the token answer is empty".to_owned());
        }
        value_ok(&self.token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch() -> Launch {
        Launch {
            v: LAUNCH_VERSION,
            argv: vec!["/bin/sh".into(), "-c".into(), "echo hi".into()],
            env: vec![("API_KEY".into(), "s3cr3t".into())],
            redact: vec!["old".into()],
            token: Some("tok".into()),
            pids_limit: None,
            file_size_limit: None,
            token_poll_secs: None,
            token_key: Some("ab".repeat(32)),
            app_jwks: None,
            visitor_env: vec![("VISITOR_ENV".into(), "live".into())],
            db_ca: None,
        }
    }

    #[test]
    fn debug_shows_no_value() {
        let l = launch();
        let d = format!("{l:?}");
        assert!(
            !d.contains("s3cr3t")
                && !d.contains("tok\"")
                && !d.contains("old")
                && !d.contains(&"ab".repeat(32)),
            "{d}"
        );
        let t = TokenAnswer {
            v: 1,
            token: "s3cr3t-token".into(),
            app_jwks: None,
        };
        assert!(!format!("{t:?}").contains("s3cr3t"));
    }

    #[test]
    fn the_checks_refuse_bad_launch_data() {
        assert!(launch().check().is_ok());
        let mut l = launch();
        l.v = 2;
        assert!(l.check().is_err());
        let mut l = launch();
        l.argv.clear();
        assert!(l.check().is_err());
        let mut l = launch();
        l.env.push(("1BAD".into(), "x".into()));
        assert!(l.check().is_err());
        let mut l = launch();
        l.env.push(("API_KEY".into(), "y".into()));
        assert!(l.check().is_err(), "a name twice");
        let mut l = launch();
        l.env[0].1 = "x".repeat(MAX_SECRET_VALUE_BYTES + 1);
        assert!(l.check().is_err());
        let mut l = launch();
        l.redact = (0..=MAX_REDACT).map(|i| format!("v{i}")).collect();
        assert!(l.check().is_err(), "more entries to redact than the cap");
        let mut l = launch();
        l.redact = (0..MAX_REDACT).map(|i| format!("v{i}")).collect();
        assert!(
            l.check().is_err(),
            "more values together than the secret limit and the tokens"
        );
        let mut l = launch();
        l.pids_limit = Some(3);
        assert!(l.check().is_err());
        let mut l = launch();
        l.file_size_limit = Some(MIN_FILE_SIZE_LIMIT - 1);
        assert!(l.check().is_err(), "a file size limit under the least");
        l.file_size_limit = Some(MIN_FILE_SIZE_LIMIT);
        assert!(l.check().is_ok());
        let mut l = launch();
        l.argv.push("a\0b".into());
        assert!(l.check().is_err());
        for bad in [("1BAD", "x"), ("A", "x\0y")] {
            let mut l = launch();
            l.visitor_env = vec![(bad.0.into(), bad.1.into())];
            assert!(l.check().is_err(), "a bad platform variable");
        }
        for bad in [String::new(), "x".repeat(MAX_APP_JWKS_BYTES + 1)] {
            let mut l = launch();
            l.app_jwks = Some(bad);
            assert!(l.check().is_err(), "a key set of a bad size");
        }
        for (ca, ok) in [
            (String::new(), false),
            ("x".repeat(MAX_DB_CA_BYTES), true),
            ("x".repeat(MAX_DB_CA_BYTES + 1), false),
        ] {
            let mut l = launch();
            l.db_ca = Some(ca);
            assert_eq!(l.check().is_ok(), ok);
        }
        for bad in [
            "",
            "AB".repeat(32).as_str(),
            "ab".repeat(31).as_str(),
            "x\r\n",
        ] {
            let mut l = launch();
            l.token_key = Some(bad.to_owned());
            assert!(l.check().is_err(), "a token key of a bad shape");
        }
    }

    /// The largest valid spec (255 previous values and its token) after 15 rotations: every
    /// earlier token fits (Kimi re-check of I6-20 in run 16, defect 3).
    #[test]
    fn the_largest_spec_with_every_kept_token_passes() {
        let l = Launch {
            v: LAUNCH_VERSION,
            argv: vec!["/app".into()],
            env: Vec::new(),
            redact: (0..MAX_SECRET_VALUES - 1)
                .map(|i| format!("previous-{i}"))
                .chain((0..MAX_KEPT_TOKENS - 1).map(|i| format!("earlier-token-{i}")))
                .collect(),
            token: Some("current-token".into()),
            pids_limit: None,
            file_size_limit: None,
            token_poll_secs: None,
            token_key: None,
            app_jwks: Some("x".repeat(MAX_APP_JWKS_BYTES)),
            visitor_env: Vec::new(),
            db_ca: None,
        };
        assert_eq!(l.check(), Ok(()));
    }

    #[test]
    fn values_cover_env_redact_and_token_and_no_platform_value() {
        let v = launch().values();
        assert_eq!(v, vec!["old", "s3cr3t", "tok"]);
    }
}
