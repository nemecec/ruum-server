//! The HTTP client of the CLI: the agent API key, the token exchange, and requests with the
//! standard Ruum error body.
//!
//! The key is exchanged at `POST /v1/oauth/token` (RFC 8693 token exchange) for a 15-minute
//! access token. The CLI keeps the key and the current token in the credentials file (mode
//! 0600) and exchanges the key again when the token is about to end or the API answers `401`.
//!
//! A person can give their own access token instead (`--token`, `RUUM_TOKEN`): it is sent as it
//! is, never saved and never exchanged. Some operations are for people only (`ruum db grant`,
//! `ruum db confirm`).

use crate::Platform;
use anyhow::{Context as _, Result, anyhow};
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The prefix of agent API keys.
pub const API_KEY_PREFIX: &str = "ruum_agent_";
const GRANT_TOKEN_EXCHANGE: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
const API_KEY_TOKEN_TYPE: &str = "urn:ruum:params:oauth:token-type:api-key";
/// A token is exchanged again this many seconds before it ends.
const TOKEN_MARGIN: u64 = 60;
/// A paged read stops with an error after this many pages.
pub const MAX_PAGES: usize = 10_000;
/// A request with a body gets one second more for each this many bytes before its answer must
/// start: the HTTP client does not tell how much of a body is still on its way.
const SLOWEST_UPLOAD_BYTES_PER_SECOND: u64 = 1024;

/// The time limits of the HTTP client. None of them limits the whole of a transfer: a large
/// upload or download on a slow line goes on while bytes move, and ends when they stop.
#[derive(Clone, Copy, Debug)]
struct HttpTimeouts {
    connect: Duration,
    /// How long the server may send nothing. More than the request timeout of the server (120
    /// seconds by default), so that the server's own answer comes first.
    silence: Duration,
    keepalive: Duration,
}

impl HttpTimeouts {
    const DEFAULT: Self = Self {
        connect: Duration::from_secs(30),
        silence: Duration::from_secs(150),
        keepalive: Duration::from_secs(30),
    };

    /// How long to wait for the start of the answer to a request with a body of `body_len` bytes.
    fn answer(&self, body_len: usize) -> Duration {
        let sending = u64::try_from(body_len).unwrap_or(u64::MAX) / SLOWEST_UPLOAD_BYTES_PER_SECOND;
        self.silence.saturating_add(Duration::from_secs(sending))
    }
}

/// Waits for `next` at most `limit`.
async fn within<T>(limit: Duration, next: impl Future<Output = reqwest::Result<T>>) -> Result<T> {
    match tokio::time::timeout(limit, next).await {
        Ok(r) => Ok(r?),
        Err(_) => Err(anyhow!(
            "the server sent nothing for {} seconds\nhint: check the network and try again",
            limit.as_secs()
        )),
    }
}

/// Reads the whole body of an answer.
async fn read_body(mut res: reqwest::Response, silence: Duration) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = within(silence, res.chunk()).await? {
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// What the credentials file holds.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Credentials {
    pub url: String,
    pub api_key: String,
    #[serde(default)]
    pub access_token: Option<String>,
    /// Unix seconds.
    #[serde(default)]
    pub expires_at: Option<u64>,
}

impl Credentials {
    pub fn load(path: &Path) -> Result<Option<Self>> {
        match std::fs::read_to_string(path) {
            Ok(s) => Ok(Some(serde_json::from_str(&s).with_context(|| {
                format!("the credentials file {} is not valid", path.display())
            })?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
        }
    }

    /// Writes the file atomically, readable only by the user.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent()
            && !dir.as_os_str().is_empty()
        {
            create_private_dir(dir)?;
        }
        let text = serde_json::to_string_pretty(self)?;
        let tmp = temp_credentials_path(path);
        let mut cleanup = crate::RemoveOnDrop::none();
        {
            use std::io::Write as _;
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                opts.mode(0o600);
            }
            let mut f = opts
                .open(&tmp)
                .with_context(|| format!("write {}", tmp.display()))?;
            cleanup.arm(tmp.clone());
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, path).with_context(|| format!("write {}", path.display()))?;
        cleanup.disarm();
        Ok(())
    }
}

fn create_private_dir(dir: &Path) -> Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .with_context(|| format!("create {}", dir.display()))
}

/// Gives the default credentials file and its folder the rights that [`Credentials::save`] gives
/// to new ones. A file system without such rights changes nothing.
pub(crate) fn make_private(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let tighten = |p: &Path, mode: u32| {
            if let Ok(meta) = std::fs::symlink_metadata(p)
                && !meta.file_type().is_symlink()
                && meta.permissions().mode() & 0o077 != 0
            {
                let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode));
            }
        };
        if let Some(dir) = path.parent() {
            tighten(dir, 0o700);
        }
        tighten(path, 0o600);
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn temp_credentials_path(path: &Path) -> PathBuf {
    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    dir.join(format!(".credentials.{}.tmp", uuid::Uuid::now_v7()))
}

fn is_absolute_dir(raw: &OsStr, platform: Platform) -> bool {
    if raw.is_empty() {
        return false;
    }
    match platform {
        Platform::Unix => raw.as_encoded_bytes().starts_with(b"/"),
        Platform::Windows => {
            let b = raw.as_encoded_bytes();
            let drive = b.len() >= 3
                && b[0].is_ascii_alphabetic()
                && b[1] == b':'
                && matches!(b[2], b'\\' | b'/');
            let unc = b.len() >= 3 && b[0] == b'\\' && b[1] == b'\\';
            drive || unc || (cfg!(windows) && Path::new(raw).is_absolute())
        }
    }
}

fn credentials_path_for(
    platform: Platform,
    xdg: Option<&OsStr>,
    home: Option<&OsStr>,
    appdata: Option<&OsStr>,
    userprofile: Option<&OsStr>,
) -> Result<PathBuf> {
    let base = xdg
        .filter(|p| is_absolute_dir(p, platform))
        .map(PathBuf::from)
        .or_else(|| {
            home.filter(|p| is_absolute_dir(p, platform))
                .map(|h| PathBuf::from(h).join(".config"))
        })
        .or_else(|| {
            (platform == Platform::Windows)
                .then_some(appdata)
                .flatten()
                .filter(|p| is_absolute_dir(p, platform))
                .map(PathBuf::from)
        })
        .or_else(|| {
            (platform == Platform::Windows)
                .then_some(userprofile)
                .flatten()
                .filter(|p| is_absolute_dir(p, platform))
                .map(|u| PathBuf::from(u).join(".config"))
        })
        .ok_or_else(|| {
            anyhow!(
                "cannot determine the credentials path: no home or config directory is set in the environment\nhint: pass --credentials or set RUUM_CREDENTIALS"
            )
        })?;
    Ok(base.join("ruum").join("credentials.json"))
}

/// The default credentials file: `$XDG_CONFIG_HOME/ruum/credentials.json` or
/// `~/.config/ruum/credentials.json` (on Windows, also `%APPDATA%\ruum\credentials.json` or
/// `%USERPROFILE%\.config\ruum\credentials.json`). Fails when none is set.
pub fn default_credentials_path() -> Result<PathBuf> {
    let xdg = std::env::var_os("XDG_CONFIG_HOME");
    let home = std::env::var_os("HOME");
    let appdata = std::env::var_os("APPDATA");
    let userprofile = std::env::var_os("USERPROFILE");
    credentials_path_for(
        Platform::current(),
        xdg.as_deref(),
        home.as_deref(),
        appdata.as_deref(),
        userprofile.as_deref(),
    )
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// An error answer of the API: `{ "error": { "code", "message", "hint", "details", "reference" } }`.
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
    /// Machine-readable details of a refusal (`pointer`, `binding`, `deployment_id`, ...).
    pub details: Option<Value>,
    /// The 10-character server error reference (5xx answers).
    pub reference: Option<String>,
    /// The `Retry-After` header in seconds (for example `503 database_not_ready`).
    pub retry_after: Option<u64>,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)?;
        if let Some(h) = &self.hint {
            write!(f, "\nhint: {h}")?;
        }
        if let Some(d) = &self.details {
            let show = match d {
                Value::Object(m) => !m.is_empty(),
                Value::Null => false,
                _ => true,
            };
            if show {
                write!(f, "\ndetails: {d}")?;
            }
        }
        if let Some(s) = self.retry_after {
            write!(f, "\nretry after: {s} s")?;
        }
        if let Some(r) = &self.reference {
            write!(f, "\nreference: {r}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ApiError {}

impl ApiError {
    async fn from_response(res: reqwest::Response, silence: Duration) -> Self {
        let status = res.status();
        let retry_after = res
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        if status.is_redirection() {
            return Self {
                status,
                code: format!("http_{}", status.as_u16()),
                message: "the server answered with a redirect, and the CLI follows none".into(),
                hint: Some("check the server URL (--url or RUUM_URL)".into()),
                details: None,
                reference: None,
                retry_after,
            };
        }
        let text = read_body(res, silence).await.unwrap_or_default();
        let text = String::from_utf8_lossy(&text);
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let e = &v["error"];
        if let Some(code) = e["code"].as_str() {
            return Self {
                status,
                code: code.to_string(),
                message: e["message"].as_str().unwrap_or_default().to_string(),
                hint: e["hint"].as_str().map(str::to_string),
                details: e.get("details").filter(|d| !d.is_null()).cloned(),
                reference: e["reference"].as_str().map(str::to_string),
                retry_after,
            };
        }
        // OAuth errors of the token endpoint (`OAuthError`):
        // `{ "error": "invalid_grant", "error_description": ..., "ruum_code": "agent_disabled" }`.
        // The Ruum code is the machine-readable code; the OAuth error stays in the message.
        if let Some(oauth) = e.as_str() {
            let description = v["error_description"]
                .as_str()
                .unwrap_or("the token request failed");
            let (code, message) = match v["ruum_code"].as_str() {
                Some(ruum) => (ruum.to_string(), format!("{description} ({oauth})")),
                None => (oauth.to_string(), description.to_string()),
            };
            let hint = match code.as_str() {
                "agent_disabled" => "ask your user to enable the agent in the web UI (Agents)",
                _ => "check the API key (ruum login --key ...)",
            };
            return Self {
                status,
                code,
                message,
                hint: Some(hint.into()),
                details: None,
                reference: None,
                retry_after,
            };
        }
        Self {
            status,
            code: format!("http_{}", status.as_u16()),
            message: if text.is_empty() {
                status.to_string()
            } else {
                text.chars().take(300).collect()
            },
            hint: None,
            details: None,
            reference: None,
            retry_after,
        }
    }
}

/// The body of a request.
#[derive(Clone, Debug)]
pub enum Body {
    None,
    Json(Value),
    Bytes(Vec<u8>),
}

/// A signed-in client.
pub struct Client {
    http: reqwest::Client,
    timeouts: HttpTimeouts,
    creds: Credentials,
    /// Where the token is saved; `None` keeps it in memory (a key from the command line).
    path: Option<PathBuf>,
    /// A person's access token: sent as it is, never exchanged or saved.
    user_token: Option<String>,
    /// The `Ruum-Tenant` header (a person names the tenant; an agent token is bound to one).
    tenant: Option<String>,
}

impl Client {
    /// A client for `url` with `api_key`. Nothing is sent yet.
    pub fn new(url: &str, api_key: &str, path: Option<PathBuf>) -> Result<Self> {
        let url = check_url(url)?;
        if !api_key.starts_with(API_KEY_PREFIX) {
            return Err(anyhow!(
                "the API key must start with {API_KEY_PREFIX}\nhint: create a key for your agent in the web UI (Agents > Keys)"
            ));
        }
        Ok(Self {
            http: http_client(HttpTimeouts::DEFAULT)?,
            timeouts: HttpTimeouts::DEFAULT,
            creds: Credentials {
                url,
                api_key: api_key.to_string(),
                access_token: None,
                expires_at: None,
            },
            path,
            user_token: None,
            tenant: None,
        })
    }

    /// True when the client acts as a person (`--token`), not as an agent.
    pub fn is_person(&self) -> bool {
        self.user_token.is_some()
    }

    /// A client for `url` with a person's access token (`--token`). Nothing is sent yet, and
    /// nothing is saved.
    pub fn with_user_token(url: &str, token: &str) -> Result<Self> {
        let url = check_url(url)?;
        let token = token.trim();
        if token.is_empty() {
            return Err(anyhow!("the access token is empty"));
        }
        if token.starts_with(API_KEY_PREFIX) {
            return Err(anyhow!(
                "--token takes a person's access token, not an agent API key\nhint: give an agent key with --api-key"
            ));
        }
        Ok(Self {
            http: http_client(HttpTimeouts::DEFAULT)?,
            timeouts: HttpTimeouts::DEFAULT,
            creds: Credentials {
                url,
                ..Credentials::default()
            },
            path: None,
            user_token: Some(token.to_string()),
            tenant: None,
        })
    }

    /// Sends the `Ruum-Tenant` header with every request from now on.
    pub fn set_tenant(&mut self, tenant: Option<String>) {
        self.tenant = tenant;
    }

    #[cfg(test)]
    fn with_timeouts(mut self, timeouts: HttpTimeouts) -> Self {
        self.http = http_client(timeouts).unwrap();
        self.timeouts = timeouts;
        self
    }

    /// The next part of the body of an answer; `None` at its end.
    pub async fn next_chunk(
        &self,
        res: &mut reqwest::Response,
    ) -> Result<Option<impl AsRef<[u8]> + use<>>> {
        within(self.timeouts.silence, res.chunk()).await
    }

    /// A client from saved credentials (the cached token is reused while it is valid).
    pub fn from_credentials(mut creds: Credentials, path: PathBuf) -> Result<Self> {
        creds.url = check_url(&creds.url)?;
        Ok(Self {
            http: http_client(HttpTimeouts::DEFAULT)?,
            timeouts: HttpTimeouts::DEFAULT,
            creds,
            path: Some(path),
            user_token: None,
            tenant: None,
        })
    }

    pub fn url(&self) -> &str {
        &self.creds.url
    }

    pub fn credentials(&self) -> &Credentials {
        &self.creds
    }

    /// Saves the credentials (the key and the current token) to `path` from now on.
    pub fn persist_to(&mut self, path: PathBuf) -> Result<()> {
        self.creds.save(&path)?;
        self.path = Some(path);
        Ok(())
    }

    /// Exchanges the key for a new access token and saves it.
    pub async fn exchange(&mut self) -> Result<()> {
        let req = self
            .http
            .post(format!("{}/v1/oauth/token", self.creds.url))
            .form(&[
                ("grant_type", GRANT_TOKEN_EXCHANGE),
                ("subject_token", self.creds.api_key.as_str()),
                ("subject_token_type", API_KEY_TOKEN_TYPE),
            ]);
        let silence = self.timeouts.silence;
        let res = within(silence, req.send())
            .await
            .with_context(|| format!("connect to {}", self.creds.url))?;
        if !res.status().is_success() {
            return Err(ApiError::from_response(res, silence).await.into());
        }
        let v: Value = serde_json::from_slice(&read_body(res, silence).await?)
            .context("read the token response")?;
        let token = v["access_token"]
            .as_str()
            .ok_or_else(|| anyhow!("the token response has no access_token"))?;
        let expires_in = v["expires_in"].as_u64().unwrap_or(900);
        self.creds.access_token = Some(token.to_string());
        self.creds.expires_at = Some(now() + expires_in);
        if let Some(p) = &self.path {
            self.creds.save(p)?;
        }
        Ok(())
    }

    async fn token(&mut self) -> Result<String> {
        if let Some(t) = &self.user_token {
            return Ok(t.clone());
        }
        let valid = matches!(
            (&self.creds.access_token, self.creds.expires_at),
            (Some(_), Some(exp)) if exp > now() + TOKEN_MARGIN
        );
        if !valid {
            self.exchange().await?;
        }
        Ok(self.creds.access_token.clone().unwrap_or_default())
    }

    /// Sends a request. A `401` exchanges the key again and retries once. Writes carry a fresh
    /// `Idempotency-Key`, the same for the retry.
    pub async fn send(
        &mut self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Body,
        headers: &[(&str, String)],
    ) -> Result<reqwest::Response> {
        check_request_path(path)?;
        let idem = (method != Method::GET && method != Method::HEAD)
            .then(|| format!("cli-{}", uuid::Uuid::now_v7()));
        let (content_type, body) = match body {
            Body::None => ("", None),
            Body::Json(v) => ("application/json", Some(serde_json::to_vec(&v)?)),
            Body::Bytes(b) => ("application/octet-stream", Some(b)),
        };
        let silence = self.timeouts.silence;
        let answer = self.timeouts.answer(body.as_ref().map_or(0, Vec::len));
        let mut retried = false;
        loop {
            let token = self.token().await?;
            let mut req = self
                .http
                .request(method.clone(), format!("{}{path}", self.creds.url))
                .bearer_auth(&token);
            if !query.is_empty() {
                req = req.query(query);
            }
            if let Some(k) = &idem {
                req = req.header("Idempotency-Key", k);
            }
            if let Some(t) = &self.tenant {
                req = req.header("Ruum-Tenant", t);
            }
            for (k, v) in headers {
                req = req.header(*k, v);
            }
            if let Some(b) = &body {
                req = req.header("Content-Type", content_type).body(b.clone());
            }
            let res = within(answer, req.send())
                .await
                .with_context(|| format!("connect to {}", self.creds.url))?;
            if res.status() == StatusCode::UNAUTHORIZED && !retried && self.user_token.is_none() {
                retried = true;
                self.creds.access_token = None;
                continue;
            }
            if !res.status().is_success() {
                return Err(ApiError::from_response(res, silence).await.into());
            }
            return Ok(res);
        }
    }

    /// Sends a request and reads the HTTP status and JSON answer (`null` for an empty body).
    pub async fn json_with_status(
        &mut self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Body,
    ) -> Result<(StatusCode, Value)> {
        let res = self.send(method, path, query, body, &[]).await?;
        let status = res.status();
        let bytes = read_body(res, self.timeouts.silence).await?;
        if bytes.is_empty() {
            return Ok((status, Value::Null));
        }
        let v = serde_json::from_slice(&bytes).context("the API answer is not JSON")?;
        Ok((status, v))
    }

    /// Sends a request and reads the JSON answer (`null` for an empty body).
    pub async fn json(
        &mut self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Body,
    ) -> Result<Value> {
        let (_, v) = self.json_with_status(method, path, query, body).await?;
        Ok(v)
    }

    pub async fn get(&mut self, path: &str, query: &[(&str, String)]) -> Result<Value> {
        self.json(Method::GET, path, query, Body::None).await
    }

    pub async fn post(&mut self, path: &str, body: Value) -> Result<Value> {
        self.json(Method::POST, path, &[], Body::Json(body)).await
    }

    /// Every item of a paged list (`items`, `next_cursor`), bounded against repeating cursors and
    /// runaway page counts.
    pub async fn all_pages(&mut self, path: &str, query: &[(&str, String)]) -> Result<Vec<Value>> {
        self.all_pages_capped(path, query, MAX_PAGES).await
    }

    /// Every item of a paged list, stopping with an error if a cursor repeats or more than
    /// `max_pages` pages are returned.
    pub async fn all_pages_capped(
        &mut self,
        path: &str,
        query: &[(&str, String)],
        max_pages: usize,
    ) -> Result<Vec<Value>> {
        let mut items = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen = HashSet::new();
        for _ in 0..max_pages {
            let mut q = query.to_vec();
            if let Some(c) = &cursor {
                q.push(("cursor", c.clone()));
            }
            let page = self.get(path, &q).await?;
            if let Some(list) = page["items"].as_array() {
                items.extend(list.iter().cloned());
            }
            match page["next_cursor"].as_str() {
                Some(c) if !c.is_empty() => {
                    if !seen.insert(c.to_string()) {
                        return Err(anyhow!(
                            "the server repeated pagination cursor {c:?} for {path}"
                        ));
                    }
                    cursor = Some(c.to_string());
                }
                _ => return Ok(items),
            }
        }
        Err(anyhow!(
            "stopped reading {path} after {max_pages} pages without reaching the end"
        ))
    }
}

/// Normalizes an API base URL (no trailing `/`) and refuses one that would send the key in
/// clear text: `http://` is allowed only for loopback hosts and `*.localhost`.
pub fn check_url(url: &str) -> Result<String> {
    let trimmed = url.trim().trim_end_matches('/');
    let parsed =
        reqwest::Url::parse(trimmed).map_err(|e| anyhow!("{trimmed} is not a valid URL: {e}"))?;
    match parsed.scheme() {
        "https" => {}
        "http" if is_local_host(&parsed) => {}
        "http" => {
            return Err(anyhow!(
                "{trimmed} uses http:// to a host that is not local; the API key would travel in clear text\nhint: use https://"
            ));
        }
        other => return Err(anyhow!("{trimmed}: the scheme {other} is not supported")),
    }
    if parsed.host().is_none() {
        return Err(anyhow!("{trimmed} has no host"));
    }
    Ok(trimmed.to_string())
}

fn is_local_host(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return ip.is_loopback();
    }
    let d = host.trim_end_matches('.').to_ascii_lowercase();
    d == "localhost" || d.ends_with(".localhost")
}

/// The HTTP client. It follows no redirects: a key, a token or a body goes only to the host that
/// the person named.
fn http_client(timeouts: HttpTimeouts) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(concat!("ruum-cli/", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(timeouts.connect)
        .tcp_keepalive(Some(timeouts.keepalive))
        .build()
        .context("build the HTTP client")
}

/// Checks that an API request path starts with `/`, has no query, fragment, backslash or control
/// characters, and contains no literal or percent-encoded dot segments (`.` or `..`).
pub(crate) fn check_request_path(path: &str) -> Result<()> {
    if !path.starts_with('/') {
        return Err(anyhow!("API request path must start with `/`: {path:?}"));
    }
    if path.contains(['?', '#', '\\', '\0']) || path.chars().any(char::is_control) {
        return Err(anyhow!(
            "API request path contains a disallowed character: {path:?}"
        ));
    }
    for seg in path.split('/') {
        if is_dot_segment(seg) {
            return Err(anyhow!(
                "API request path must not contain dot segments: {path:?}"
            ));
        }
    }
    Ok(())
}

fn is_dot_segment(seg: &str) -> bool {
    let seg = seg.to_ascii_lowercase().replace("%2e", ".");
    seg == "." || seg == ".."
}

/// Percent-encodes one path segment (RFC 3986 unreserved characters stay, except `.` and `..`
/// whose dots are percent-encoded).
pub fn encode_segment(s: &str) -> String {
    if s == "." {
        return "%2E".to_string();
    }
    if s == ".." {
        return "%2E%2E".to_string();
    }
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Encodes one identifier segment (grant, deployment, or approval ID), refusing empty strings and
/// dot segments (`.` or `..`).
pub fn encode_id_segment(id: &str, label: &str) -> Result<String> {
    if id.is_empty() || id == "." || id == ".." {
        return Err(
            crate::ExitError::usage(format!("{label} {id:?} is not a valid identifier")).into(),
        );
    }
    Ok(encode_segment(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_segment_escapes_dot_segments() {
        assert_eq!(encode_segment("."), "%2E");
        assert_eq!(encode_segment(".."), "%2E%2E");
        assert_eq!(encode_segment("a/b"), "a%2Fb");
        assert_eq!(encode_segment("plan.md"), "plan.md");
        assert_eq!(encode_segment("a..b"), "a..b");
        assert_eq!(encode_segment(".ruum"), ".ruum");
    }

    #[test]
    fn encode_id_segment_refuses_empty_and_dots() {
        assert!(encode_id_segment("", "grant ID").is_err());
        assert!(encode_id_segment(".", "grant ID").is_err());
        assert!(encode_id_segment("..", "grant ID").is_err());
        assert_eq!(
            encode_id_segment("00000000-0000-7000-8000-000000000001", "grant ID").unwrap(),
            "00000000-0000-7000-8000-000000000001"
        );
    }

    #[test]
    fn request_paths_refuse_dot_segments_and_disallowed_chars() {
        check_request_path("/v1/nodes/by-path/Projects/.ruum/planner.tar.gz").unwrap();
        check_request_path("/v1/databases/db1/access-grants/g1").unwrap();
        for bad in [
            "v1/nodes",
            "/v1/nodes/by-path/../agents",
            "/v1/nodes/by-path/./agents",
            "/v1/databases/db1/access-grants/%2E%2E",
            "/v1/databases/db1/access-grants/%2e%2e",
            "/v1/databases/db1/access-grants/.%2e",
            "/v1/databases/db1/access-grants/%2e.",
            "/v1/databases/db1/access-grants/%2E",
            "/v1/nodes?limit=1",
            "/v1/nodes#frag",
            "/v1/nodes\\a",
            "/v1/nodes/\0a",
        ] {
            assert!(check_request_path(bad).is_err(), "expected error for {bad}");
        }
    }

    #[test]
    fn default_credentials_path_rules_for_unix_and_windows() {
        // Linux and macOS: XDG_CONFIG_HOME takes precedence when absolute; otherwise HOME/.config.
        assert_eq!(
            credentials_path_for(
                Platform::Unix,
                Some(OsStr::new("/home/mari/.xdg")),
                Some(OsStr::new("/home/mari")),
                None,
                None,
            )
            .unwrap(),
            PathBuf::from("/home/mari/.xdg/ruum/credentials.json")
        );
        // Relative XDG_CONFIG_HOME is ignored in favour of absolute HOME.
        assert_eq!(
            credentials_path_for(
                Platform::Unix,
                Some(OsStr::new("relative/xdg")),
                Some(OsStr::new("/Users/mari")),
                None,
                None,
            )
            .unwrap(),
            PathBuf::from("/Users/mari/.config/ruum/credentials.json")
        );
        // Without an absolute folder there is no default.
        assert!(credentials_path_for(Platform::Unix, None, None, None, None).is_err());
        assert!(
            credentials_path_for(
                Platform::Unix,
                None,
                Some(OsStr::new("relative")),
                None,
                None,
            )
            .is_err()
        );
        assert!(
            credentials_path_for(
                Platform::Unix,
                None,
                None,
                Some(OsStr::new(r"C:\Users\mari\AppData\Roaming")),
                Some(OsStr::new(r"C:\Users\mari")),
            )
            .is_err()
        );

        // Windows: XDG_CONFIG_HOME -> HOME -> APPDATA -> USERPROFILE.
        let win_xdg = credentials_path_for(
            Platform::Windows,
            Some(OsStr::new(r"C:\Users\mari\xdg")),
            None,
            Some(OsStr::new(r"C:\Users\mari\AppData\Roaming")),
            None,
        )
        .unwrap();
        assert!(win_xdg.starts_with(r"C:\Users\mari\xdg"));
        assert!(win_xdg.ends_with(Path::new("ruum").join("credentials.json")));

        let win_appdata = credentials_path_for(
            Platform::Windows,
            None,
            None,
            Some(OsStr::new(r"C:\Users\mari\AppData\Roaming")),
            Some(OsStr::new(r"C:\Users\mari")),
        )
        .unwrap();
        assert!(win_appdata.starts_with(r"C:\Users\mari\AppData\Roaming"));
        assert!(win_appdata.ends_with(Path::new("ruum").join("credentials.json")));

        let win_profile = credentials_path_for(
            Platform::Windows,
            None,
            None,
            None,
            Some(OsStr::new(r"C:\Users\mari")),
        )
        .unwrap();
        assert!(win_profile.starts_with(r"C:\Users\mari"));
        assert!(win_profile.ends_with(Path::new(".config").join("ruum").join("credentials.json")));

        let win_unc = credentials_path_for(
            Platform::Windows,
            None,
            None,
            Some(OsStr::new(r"\\fileserver\mari\AppData")),
            None,
        )
        .unwrap();
        assert!(win_unc.starts_with(r"\\fileserver\mari\AppData"));

        assert!(credentials_path_for(Platform::Windows, None, None, None, None).is_err());
        assert!(
            credentials_path_for(
                Platform::Windows,
                None,
                None,
                Some(OsStr::new(r"C:relative")),
                Some(OsStr::new(r"relative\dir")),
            )
            .is_err()
        );
    }

    #[test]
    fn credentials_save_creates_private_dir_and_file_and_ignores_stale_tmp() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("ruum");
        let creds_path = dir.join("credentials.json");
        let creds = Credentials {
            url: "https://ruum.localhost".into(),
            api_key: "ruum_agent_test".into(),
            access_token: Some("tok1".into()),
            expires_at: Some(1_900_000_000),
        };
        creds.save(&creds_path).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(
                dir_mode, 0o700,
                "config dir mode must be 0700: {dir_mode:o}"
            );
            let file_mode = std::fs::metadata(&creds_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(
                file_mode, 0o600,
                "credentials file mode must be 0600: {file_mode:o}"
            );
        }

        // Existing credentials at the same path continue to load and tighten rights on save.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&creds_path, std::fs::Permissions::from_mode(0o644)).unwrap();
            let loaded = Credentials::load(&creds_path).unwrap().unwrap();
            assert_eq!(loaded.api_key, "ruum_agent_test");

            // A credentials.tmp that is there has no effect on the rights of the saved file.
            let stale_tmp = creds_path.with_extension("tmp");
            std::fs::write(&stale_tmp, b"old").unwrap();
            std::fs::set_permissions(&stale_tmp, std::fs::Permissions::from_mode(0o644)).unwrap();
            creds.save(&creds_path).unwrap();
            let file_mode = std::fs::metadata(&creds_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600, "saved mode must be 0600: {file_mode:o}");
            std::fs::remove_file(&stale_tmp).unwrap();

            // A symbolic link at credentials.tmp stays as it is, and so does its target.
            let outside = root.path().join("keep.txt");
            std::fs::write(&outside, b"untouched").unwrap();
            std::os::unix::fs::symlink(&outside, &stale_tmp).unwrap();
            creds.save(&creds_path).unwrap();
            assert_eq!(std::fs::read(&outside).unwrap(), b"untouched");
        }

        // Concurrent saves finish cleanly and leave valid JSON.
        #[cfg(unix)]
        {
            let mut handles = Vec::new();
            for i in 0..8 {
                let path = creds_path.clone();
                handles.push(std::thread::spawn(move || {
                    let c = Credentials {
                        url: "https://ruum.localhost".into(),
                        api_key: "ruum_agent_test".into(),
                        access_token: Some(format!("tok-{i}")),
                        expires_at: Some(1_900_000_000 + i),
                    };
                    c.save(&path).unwrap();
                }));
            }
            for h in handles {
                h.join().unwrap();
            }
            let loaded = Credentials::load(&creds_path).unwrap().unwrap();
            assert_eq!(loaded.api_key, "ruum_agent_test");
        }
    }

    #[tokio::test]
    async fn http_timeouts_end_silence_without_cutting_slow_streams() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        async fn read_request_headers(sock: &mut tokio::net::TcpStream) {
            let mut req = Vec::new();
            let mut buf = [0u8; 1024];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") && req.len() < 8192 {
                match sock.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => req.extend_from_slice(&buf[..n]),
                }
            }
        }

        let timeouts = HttpTimeouts {
            connect: Duration::from_secs(5),
            silence: Duration::from_millis(1500),
            keepalive: Duration::from_secs(30),
        };

        // A server that sends nothing ends the request.
        let silent_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let silent_addr = silent_listener.local_addr().unwrap();
        let silent_task = tokio::spawn(async move {
            if let Ok((mut sock, _)) = silent_listener.accept().await {
                read_request_headers(&mut sock).await;
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
        let mut client = Client::with_user_token(&format!("http://{silent_addr}"), "tok")
            .unwrap()
            .with_timeouts(timeouts);
        let res = tokio::time::timeout(Duration::from_secs(20), client.get("/v1/me", &[])).await;
        silent_task.abort();
        match res {
            Ok(Err(e)) => assert!(format!("{e:#}").contains("sent nothing"), "{e:#}"),
            Ok(Ok(v)) => panic!("a silent server must fail, got {v}"),
            Err(_) => panic!("the limit did not end the request before the outer deadline"),
        }

        // A download that takes longer than the limit goes on while each gap is shorter.
        let slow_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let slow_addr = slow_listener.local_addr().unwrap();
        let slow_task = tokio::spawn(async move {
            if let Ok((mut sock, _)) = slow_listener.accept().await {
                read_request_headers(&mut sock).await;
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\nConnection: close\r\n\r\n",
                    )
                    .await;
                let _ = sock.flush().await;
                for _ in 0..5 {
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    let _ = sock.write_all(b"0123456789").await;
                    let _ = sock.flush().await;
                }
            }
        });
        let mut client = Client::with_user_token(&format!("http://{slow_addr}"), "tok")
            .unwrap()
            .with_timeouts(timeouts);
        let mut res = client
            .send(Method::GET, "/v1/nodes/n1/content", &[], Body::None, &[])
            .await
            .expect("the answer starts in time");
        let mut received = Vec::new();
        while let Some(chunk) = client.next_chunk(&mut res).await.expect("slow chunk") {
            received.extend_from_slice(chunk.as_ref());
        }
        slow_task.await.unwrap();
        assert_eq!(received, b"0123456789".repeat(5));

        // An upload has the time that its size needs on a slow line.
        let up_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_addr = up_listener.local_addr().unwrap();
        let up_task = tokio::spawn(async move {
            let (mut sock, _) = up_listener.accept().await.unwrap();
            let mut got = 0usize;
            let mut buf = vec![0u8; 16 * 1024];
            while got < 128 * 1024 {
                tokio::time::sleep(Duration::from_millis(250)).await;
                match sock.read(&mut buf).await.unwrap() {
                    0 => break,
                    n => got += n,
                }
            }
            // The rest of the request (its head) may still be in the socket: read it too.
            while let Ok(Ok(n)) =
                tokio::time::timeout(Duration::from_millis(50), sock.read(&mut buf)).await
                && n > 0
            {}
            sock.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
        });
        let mut client = Client::with_user_token(&format!("http://{up_addr}"), "tok")
            .unwrap()
            .with_timeouts(timeouts);
        let started = std::time::Instant::now();
        client
            .send(
                Method::PUT,
                "/v1/uploads/u1/chunks/c1",
                &[],
                Body::Bytes(vec![7; 128 * 1024]),
                &[],
            )
            .await
            .expect("a slow upload goes on");
        assert!(started.elapsed() > timeouts.silence);
        up_task.await.unwrap();
    }

    #[test]
    fn the_wait_for_an_answer_grows_with_the_body() {
        let t = HttpTimeouts::DEFAULT;
        assert_eq!(t.answer(0), t.silence);
        assert_eq!(
            t.answer(4 * 1024 * 1024),
            t.silence + Duration::from_secs(4096)
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_default_file_and_folder_become_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let set = |p: &Path, m| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        };
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("ruum");
        let file = dir.join("credentials.json");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(&file, b"{}").unwrap();
        set(&dir, 0o755);
        set(&file, 0o644);
        make_private(&file);
        assert_eq!((mode(&dir), mode(&file)), (0o700, 0o600));
        // Rights that are narrower stay.
        set(&file, 0o400);
        make_private(&file);
        assert_eq!(mode(&file), 0o400);
        // Nothing there: nothing happens.
        make_private(&root.path().join("none/credentials.json"));
    }
}
