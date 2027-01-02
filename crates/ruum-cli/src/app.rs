//! `ruum app ...`: the web app commands (card M-2a; docs/STEP3.md section 9).
//!
//! An app is addressed by its path from the tenant root (`/Projects/planner`) or by its node
//! UUID. Each command prints plain text for people, or the API's JSON with `--json`. Progress
//! and warnings go to stderr; results go to stdout.
//!
//! `ruum app deploy` packs a local folder into a deterministic `.tar.gz`, uploads it as one
//! versioned file per app (`<project>/.ruum/<slug>.tar.gz`, with `coalesce: false` so every
//! deploy keeps its own version), starts a preview deployment, and waits with stage progress.
//!
//! Log lines are untrusted data from app users: control characters (including ANSI escapes)
//! are escaped before printing, and personal/secret fields render as `<pseudonym ...>` or
//! `<hidden ...>` markers.

mod events;

use crate::client::{ApiError, Body, encode_id_segment};
use crate::db::cell_text;
use crate::{Ctx, ExitError, s, split_path, upload};
use anyhow::{Context as _, Result, anyhow, bail};
use clap::{Subcommand, ValueEnum};
use flate2::{Compression, GzBuilder};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use std::collections::{HashSet, VecDeque};
use std::io::{IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

/// Maximum folder nesting when packing a local folder (matches the server's folder source limit).
const MAX_PACK_DEPTH: usize = 32;
/// Maximum entry path length in bytes (matches `ruum_core::apps::archive::MAX_NAME_BYTES`).
const MAX_ARCHIVE_PATH_BYTES: usize = 1024;
/// Maximum number of `?wait=30` rounds while waiting for a deployment or approval.
const MAX_WAIT_ROUNDS: usize = 120;
/// Delay between `--follow` log polls.
const LOG_FOLLOW_POLL: Duration = Duration::from_secs(5);
/// Maximum remembered log keys for `--follow` deduplication.
const LOG_SEEN_CAP: usize = 4096;
/// Maximum pages read in one `--follow` poll before older new records are skipped (with a note).
const LOG_FOLLOW_MAX_PAGES: usize = 10;

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum AccessArg {
    /// Sign-in and access on the app node (the default).
    Platform,
    /// Anyone on the internet (needs a person and tenant approval).
    Public,
}

impl AccessArg {
    fn as_str(self) -> &'static str {
        match self {
            AccessArg::Platform => "platform",
            AccessArg::Public => "public",
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum LogLevelArg {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Fatal,
}

impl LogLevelArg {
    fn as_str(self) -> &'static str {
        match self {
            LogLevelArg::Trace => "trace",
            LogLevelArg::Debug => "debug",
            LogLevelArg::Info => "info",
            LogLevelArg::Warn => "warn",
            LogLevelArg::Error => "error",
            LogLevelArg::Fatal => "fatal",
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum LogOriginArg {
    Backend,
    Frontend,
    Platform,
}

impl LogOriginArg {
    fn as_str(self) -> &'static str {
        match self {
            LogOriginArg::Backend => "backend",
            LogOriginArg::Frontend => "frontend",
            LogOriginArg::Platform => "platform",
        }
    }
}

#[derive(Subcommand, Debug)]
pub enum AppCommand {
    /// Create a web app node in a folder. It waits for its first deployment.
    Create {
        /// The app path (/Projects/planner), or the parent folder when NAME is also given.
        path: String,
        /// The name of the app node when the first argument is the parent folder.
        name: Option<String>,
        /// Who may open the app (`platform` default, or `public` when approved for the space).
        #[arg(long, value_enum)]
        access: Option<AccessArg>,
        /// When the name is taken in the folder, add " (2)" instead of failing.
        #[arg(long)]
        rename: bool,
        /// Reuse a former app address of this space (people only, with manage on the folder).
        #[arg(long)]
        reuse_retired_address: bool,
    },
    /// Pack a folder (or upload an archive) and start a preview deployment.
    Deploy {
        /// The app path (/Projects/planner) or node ID.
        app: String,
        /// Local folder (default: current directory) or local archive file (.tar.gz, .tar, .zip).
        #[arg(conflicts_with_all = ["from_folder", "from_file"])]
        source: Option<PathBuf>,
        /// Deploy a folder that is already in Ruum (`source.kind: folder`).
        #[arg(long, value_name = "REMOTE_PATH", conflicts_with = "from_file")]
        from_folder: Option<String>,
        /// Deploy an archive file that is already in Ruum (`source.kind: file`).
        #[arg(long, value_name = "REMOTE_PATH")]
        from_file: Option<String>,
        /// A specific version ID of the remote archive file (with --from-file).
        #[arg(long, requires = "from_file")]
        version: Option<String>,
        /// A short label for this deployment (for example "Fix map").
        #[arg(long)]
        label: Option<String>,
        /// A draft label: previews with the same draft share database branches.
        #[arg(long)]
        draft: Option<String>,
        /// Wait until the deployment settles (the default unless --no-wait is given).
        #[arg(long, conflicts_with = "no_wait")]
        wait: bool,
        /// Return immediately after starting the deployment without waiting for stages.
        #[arg(long)]
        no_wait: bool,
    },
    /// Show a web app's status, address, live version, previews, or one deployment's stages.
    Status {
        /// The app path (/Projects/planner) or node ID.
        app: String,
        /// Show one deployment (stages, bindings and browser check) instead of the app summary.
        #[arg(long)]
        deployment: Option<String>,
        /// Wait until `--deployment` finishes, showing stage progress on stderr.
        #[arg(long, requires = "deployment")]
        wait: bool,
    },
    /// Make a ready preview live, or roll back to an older live deployment.
    Publish {
        /// The app path (/Projects/planner) or node ID.
        app: String,
        /// The deployment ID to publish (optional when the app has one ready preview).
        deployment: Option<String>,
        /// An approved publish request ID (for agents after a person approves).
        #[arg(long)]
        approval: Option<String>,
        /// Roll back across a migration (keeps the current database schema).
        #[arg(long)]
        force: bool,
        /// Wait for a person's approval (for agents) and for the release to go live.
        #[arg(long)]
        wait: bool,
        /// Publish without asking (a person's publish asks on a terminal and needs --yes in
        /// scripts; an agent's publish never asks, it makes a publish request).
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Search or follow the logs of a web app (needs edit).
    Logs {
        /// The app path (/Projects/planner) or node ID.
        app: String,
        /// Words to search for, or a pseudonym (`p_...`).
        #[arg(short = 'q', long = "query")]
        query: Option<String>,
        /// Filter by log level.
        #[arg(long, value_enum)]
        level: Option<LogLevelArg>,
        /// Filter by record origin.
        #[arg(long, value_enum)]
        origin: Option<LogOriginArg>,
        /// Filter to one deployment or preview ID.
        #[arg(long, alias = "preview")]
        deployment: Option<String>,
        /// Filter to one OpenTelemetry trace ID (32 lower-case hex characters).
        #[arg(long)]
        trace: Option<String>,
        /// Start time: RFC 3339 timestamp or duration (for example 15m, 1h, 7d).
        #[arg(long)]
        since: Option<String>,
        /// End time: RFC 3339 timestamp or duration (not with --follow).
        #[arg(long, conflicts_with = "follow")]
        until: Option<String>,
        /// Maximum records per page.
        #[arg(long, default_value_t = 100)]
        limit: u32,
        /// Continue from the `next cursor` of an earlier call (not with --follow).
        #[arg(long, conflicts_with = "follow")]
        cursor: Option<String>,
        /// Keep polling for new log records (with --json, prints NDJSON).
        #[arg(short = 'f', long)]
        follow: bool,
    },
    /// See the events that a web app receives, and send undelivered ones again.
    #[command(subcommand)]
    Events(events::EventsCommand),
}

/// Resolved app identity: node ID, optional path from root, and the folder path of its parent.
struct AppTarget {
    id: String,
    display: String,
    parent_path: Option<String>,
}

impl Ctx<'_> {
    pub(crate) async fn app(&mut self, cmd: AppCommand) -> Result<()> {
        match cmd {
            AppCommand::Events(cmd) => self.app_events(cmd).await,
            AppCommand::Create {
                path,
                name,
                access,
                rename,
                reuse_retired_address,
            } => {
                self.app_create(
                    &path,
                    name.as_deref(),
                    access,
                    rename,
                    reuse_retired_address,
                )
                .await
            }
            AppCommand::Deploy {
                app,
                source,
                from_folder,
                from_file,
                version,
                label,
                draft,
                wait: _,
                no_wait,
            } => {
                self.app_deploy(
                    &app,
                    source.as_deref(),
                    from_folder.as_deref(),
                    from_file.as_deref(),
                    version.as_deref(),
                    label,
                    draft,
                    !no_wait,
                )
                .await
            }
            AppCommand::Status {
                app,
                deployment,
                wait,
            } => self.app_status(&app, deployment.as_deref(), wait).await,
            AppCommand::Publish {
                app,
                deployment,
                approval,
                force,
                wait,
                yes,
            } => {
                self.app_publish(
                    &app,
                    deployment.as_deref(),
                    approval.as_deref(),
                    force,
                    wait,
                    yes,
                )
                .await
            }
            AppCommand::Logs {
                app,
                query,
                level,
                origin,
                deployment,
                trace,
                since,
                until,
                limit,
                cursor,
                follow,
            } => {
                self.app_logs(
                    &app,
                    LogArgs {
                        query,
                        level,
                        origin,
                        deployment,
                        trace,
                        since,
                        until,
                        limit,
                        cursor,
                        follow,
                    },
                )
                .await
            }
        }
    }

    /// Resolves an app by path (`/Projects/planner`) or node UUID.
    async fn resolve_app(&mut self, target: &str) -> Result<AppTarget> {
        if uuid::Uuid::parse_str(target).is_ok() {
            return Ok(AppTarget {
                id: target.to_string(),
                display: target.to_string(),
                parent_path: None,
            });
        }
        let node = self.resolve(target).await?;
        if node["type"] != "webapp" {
            bail!("{target}: not a web app");
        }
        let mut parts = split_path(target)?;
        parts.pop();
        let parent_path = if parts.is_empty() {
            String::new()
        } else {
            format!("/{}", parts.join("/"))
        };
        Ok(AppTarget {
            id: s(&node, "id"),
            display: target.to_string(),
            parent_path: Some(parent_path),
        })
    }

    async fn app_create(
        &mut self,
        path: &str,
        name: Option<&str>,
        access: Option<AccessArg>,
        rename: bool,
        reuse_retired_address: bool,
    ) -> Result<()> {
        let (folder_path, app_name) = match name {
            Some(n) => (path.to_string(), n.to_string()),
            None => {
                let mut parts = split_path(path)?;
                let Some(n) = parts.pop() else {
                    bail!(
                        "app create: give a path or folder and name, for example /Projects/planner or /Projects \"Garden planner\""
                    );
                };
                let folder = if parts.is_empty() {
                    "/".to_string()
                } else {
                    format!("/{}", parts.join("/"))
                };
                (folder, n)
            }
        };
        let parent = self.resolve(&folder_path).await?;
        if parent["kind"] != "folder" {
            bail!("{folder_path}: not a folder");
        }
        let mut body = json!({
            "parent_id": parent["id"],
            "name": app_name,
        });
        if let Some(a) = access {
            body["settings"] = json!({ "access": a.as_str() });
        }
        if rename {
            body["on_conflict"] = Value::String("rename".into());
        }
        if reuse_retired_address {
            body["reuse_retired_address"] = Value::Bool(true);
        }
        let w = self.c.post("/v1/apps", body).await?;
        if self.json {
            return self.print_json(&w);
        }
        let app = &w["app"];
        let actual_name = s(&app["node"], "name");
        let id = s(&app["node"], "id");
        let folder_display = if folder_path == "/" || folder_path.is_empty() {
            "/".to_string()
        } else {
            format!("/{}", split_path(&folder_path)?.join("/"))
        };
        let app_path = if folder_display == "/" {
            format!("/{actual_name}")
        } else {
            format!("{folder_display}/{actual_name}")
        };
        writeln!(
            self.out,
            "created the app {actual_name} in {folder_display} ({id}, not live yet)"
        )?;
        writeln!(self.out, "address: {}", s(app, "url"))?;
        writeln!(
            self.out,
            "hint: deploy a folder with `ruum app deploy {app_path} .`"
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn app_deploy(
        &mut self,
        target: &str,
        local_source: Option<&Path>,
        from_folder: Option<&str>,
        from_file: Option<&str>,
        version: Option<&str>,
        label: Option<String>,
        draft: Option<String>,
        wait: bool,
    ) -> Result<()> {
        let app_target = self.resolve_app(target).await?;
        let source_req = if let Some(remote_folder) = from_folder {
            let folder = self.resolve(remote_folder).await?;
            if folder["kind"] != "folder" {
                bail!("{remote_folder}: not a folder");
            }
            json!({ "kind": "folder", "node_id": folder["id"] })
        } else if let Some(remote_file) = from_file {
            let file = self.resolve(remote_file).await?;
            if file["kind"] != "file" {
                bail!("{remote_file}: not a file");
            }
            let mut src = json!({ "kind": "file", "node_id": file["id"] });
            if let Some(v) = version {
                src["version_id"] = Value::String(v.to_string());
            }
            src
        } else {
            let local = local_source.unwrap_or_else(|| Path::new("."));
            let meta =
                std::fs::metadata(local).with_context(|| format!("read {}", local.display()))?;
            let (archive_bytes, content_type) = if meta.is_dir() {
                let packed = pack_dir_tar_gz(local)?;
                let mut err = std::io::stderr().lock();
                for rel in &packed.skipped_secrets {
                    let _ = writeln!(
                        err,
                        "skipped {rel}: secrets go in the app's secrets, not in the archive"
                    );
                }
                (packed.bytes, "application/gzip")
            } else if meta.is_file() {
                let bytes =
                    std::fs::read(local).with_context(|| format!("read {}", local.display()))?;
                let ct = content_type_for_archive(local, &bytes);
                (bytes, ct)
            } else {
                bail!("{}: not a file or folder", local.display());
            };
            let app = self
                .c
                .get(&format!("/v1/apps/{}", app_target.id), &[])
                .await?;
            let (archive_id, archive_version) = self
                .upload_app_archive(
                    &app,
                    app_target.parent_path.as_deref(),
                    &archive_bytes,
                    content_type,
                )
                .await?;
            json!({
                "kind": "file",
                "node_id": archive_id,
                "version_id": archive_version,
            })
        };

        let mut body = json!({ "source": source_req });
        if let Some(l) = label {
            body["label"] = Value::String(l);
        }
        if let Some(d) = draft {
            body["draft"] = Value::String(d);
        }
        let started = self
            .c
            .post(&format!("/v1/apps/{}/deployments", app_target.id), body)
            .await?;

        if !wait {
            if self.json {
                return self.print_json(&started);
            }
            writeln!(
                self.out,
                "deployment started: {} (state: {})",
                s(&started, "id"),
                s(&started, "state")
            )?;
            writeln!(
                self.out,
                "hint: check progress with `ruum app status {} --deployment {} --wait`",
                app_target.display,
                s(&started, "id")
            )?;
            return Ok(());
        }

        let settled = self.wait_for_deployment(&app_target.id, started).await?;
        if settled["state"] == "failed" {
            if self.json {
                self.print_json(&settled)?;
            }
            return Err(deployment_failure_error(&settled));
        }
        if self.json {
            return self.print_json(&settled);
        }
        self.print_deployment_ready(&app_target.display, &settled)
    }

    /// Uploads `bytes` to `<app parent>/.ruum/<slug>.tar.gz`, creating `.ruum` if needed and
    /// adding a new version (`coalesce: false`) when the archive file already exists.
    async fn upload_app_archive(
        &mut self,
        app: &Value,
        parent_path: Option<&str>,
        bytes: &[u8],
        content_type: &str,
    ) -> Result<(String, String)> {
        let parent_id = app["node"]["parent_id"]
            .as_str()
            .ok_or_else(|| anyhow!("the app node has no parent folder"))?
            .to_string();
        let slug = app["slug"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| sanitize_filename(&s(&app["node"], "name")));
        let archive_name = format!("{slug}.tar.gz");

        let dot_ruum_id = self
            .find_or_create_dot_ruum(&parent_id, parent_path)
            .await?;
        let existing = match parent_path {
            Some(pp) => {
                self.try_resolve(&format!("{pp}/.ruum/{archive_name}"))
                    .await?
            }
            None => self.find_child(&dot_ruum_id, &archive_name).await?,
        };
        let target = match existing {
            Some(n) if n["kind"] == "file" => json!({
                "target": "new_version",
                "node_id": s(&n, "id"),
                "base_version": n["head_version"],
                "content_type": content_type,
                "coalesce": false,
            }),
            Some(_) => bail!(".ruum/{archive_name} already exists and is not a file"),
            None => json!({
                "target": "new_file",
                "parent_id": dot_ruum_id,
                "name": archive_name,
                "content_type": content_type,
                "on_conflict": "fail",
            }),
        };
        let uploaded = upload::upload_bytes(self.c, bytes, target).await?;
        let node_id = s(&uploaded.write["node"], "id");
        let version_id = s(&uploaded.write["version"], "id");
        Ok((node_id, version_id))
    }

    async fn find_or_create_dot_ruum(
        &mut self,
        parent_id: &str,
        parent_path: Option<&str>,
    ) -> Result<String> {
        let existing = match parent_path {
            Some(pp) => self.try_resolve(&format!("{pp}/.ruum")).await?,
            None => self.find_child(parent_id, ".ruum").await?,
        };
        if let Some(n) = existing {
            if n["kind"] != "folder" {
                bail!(".ruum already exists and is not a folder");
            }
            return Ok(s(&n, "id"));
        }
        match self.create_folder(parent_id, ".ruum").await {
            Ok(n) => Ok(s(&n, "id")),
            Err(e)
                if e.downcast_ref::<ApiError>()
                    .is_some_and(|a| a.code == "name_taken") =>
            {
                let again = match parent_path {
                    Some(pp) => self.try_resolve(&format!("{pp}/.ruum")).await?,
                    None => self.find_child(parent_id, ".ruum").await?,
                };
                match again {
                    Some(n) if n["kind"] == "folder" => Ok(s(&n, "id")),
                    _ => Err(e),
                }
            }
            Err(e) => Err(e),
        }
    }

    async fn find_child(&mut self, folder_id: &str, name: &str) -> Result<Option<Value>> {
        let items = self
            .c
            .all_pages(
                &format!("/v1/nodes/{folder_id}/children"),
                &[("limit", "1000".into())],
            )
            .await?;
        Ok(items.into_iter().find(|n| n["name"] == name))
    }

    /// Waits for a deployment to leave `pending` / `running` using `?wait=30`, writing stage
    /// progress to stderr when not in `--json` mode.
    async fn wait_for_deployment(&mut self, app_id: &str, mut dep: Value) -> Result<Value> {
        let dep_id = s(&dep, "id");
        let is_tty = std::io::stderr().is_terminal();
        let mut last_line = String::new();
        let mut printed = false;

        for round in 0..MAX_WAIT_ROUNDS {
            if !self.json {
                emit_progress(
                    &mut last_line,
                    &mut printed,
                    is_tty,
                    &stage_progress_line(&dep),
                );
            }
            if !is_moving_deployment(&dep) {
                break;
            }
            let prev_state = dep["state"].clone();
            let prev_stages = dep["stages"].clone();
            let started_at = Instant::now();
            let dep_seg = encode_id_segment(&dep_id, "deployment ID")?;
            dep = self
                .c
                .get(
                    &format!("/v1/apps/{app_id}/deployments/{dep_seg}"),
                    &[("wait", "30".into())],
                )
                .await?;
            if is_moving_deployment(&dep)
                && dep["state"] == prev_state
                && dep["stages"] == prev_stages
                && round > 0
                && started_at.elapsed() < Duration::from_millis(200)
            {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
        if !self.json && printed {
            emit_progress(
                &mut last_line,
                &mut printed,
                is_tty,
                &stage_progress_line(&dep),
            );
            if is_tty {
                let mut err = std::io::stderr().lock();
                let _ = writeln!(err);
            }
        }
        if is_moving_deployment(&dep) {
            bail!(
                "timed out waiting for deployment {dep_id} (last state: {})\nhint: check later with `ruum app status {app_id} --deployment {dep_id}`",
                s(&dep, "state")
            );
        }
        Ok(dep)
    }

    fn print_deployment_ready(&mut self, app_display: &str, dep: &Value) -> Result<()> {
        let dep_id = s(dep, "id");
        let state = s(dep, "state");
        if let Some(url) = dep["url"].as_str() {
            writeln!(self.out, "{url}")?;
        }
        writeln!(self.out, "deployment: {dep_id} ({state})")?;
        if let Some(label) = dep["label"].as_str() {
            writeln!(self.out, "label: {}", sanitize_log_text(label))?;
        }
        if let Some(draft) = dep["draft"].as_str() {
            writeln!(self.out, "draft: {draft}")?;
        }
        print_stage_warnings(dep);
        if let Some(check) = dep["check"].as_object() {
            let passed = check.get("passed").and_then(Value::as_bool).unwrap_or(true);
            if !passed {
                let console = check
                    .get("console_errors")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let failed = check
                    .get("failed_requests")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let server = check
                    .get("server_errors")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                writeln!(
                    self.out,
                    "browser check: failed ({console} console errors, {failed} failed requests, {server} server errors)"
                )?;
                for d in dep["check"]["details"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(5)
                {
                    writeln!(
                        self.out,
                        "  {} {}: {}",
                        sanitize_log_text(d["route"].as_str().unwrap_or_default()),
                        s(d, "kind"),
                        sanitize_log_text(d["message"].as_str().unwrap_or_default())
                    )?;
                }
            }
        }
        if state == "ready" {
            writeln!(
                self.out,
                "hint: publish with `ruum app publish {app_display} {dep_id}`"
            )?;
        }
        Ok(())
    }

    async fn app_status(
        &mut self,
        target: &str,
        deployment: Option<&str>,
        wait: bool,
    ) -> Result<()> {
        let app_target = self.resolve_app(target).await?;
        if let Some(dep_id) = deployment {
            let dep_seg = encode_id_segment(dep_id, "deployment ID")?;
            let mut dep = self
                .c
                .get(
                    &format!("/v1/apps/{}/deployments/{dep_seg}", app_target.id),
                    &[],
                )
                .await?;
            if wait && is_moving_deployment(&dep) {
                dep = self.wait_for_deployment(&app_target.id, dep).await?;
            }
            if self.json {
                self.print_json(&dep)?;
                if dep["state"] == "failed" && wait {
                    return Err(deployment_failure_error(&dep));
                }
                return Ok(());
            }
            if dep["state"] == "failed" && wait {
                return Err(deployment_failure_error(&dep));
            }
            return self.print_deployment_detail(&dep);
        }

        let app = self
            .c
            .get(&format!("/v1/apps/{}", app_target.id), &[])
            .await?;
        if self.json {
            return self.print_json(&app);
        }
        let name = s(&app["node"], "name");
        let id = s(&app["node"], "id");
        let st = &app["status"];
        let settings = &app["settings"];
        writeln!(self.out, "app {} ({id})", sanitize_log_text(&name))?;
        writeln!(self.out, "address: {}", s(&app, "url"))?;
        writeln!(self.out, "access: {}", s(settings, "access"))?;
        let mut state = s(st, "state");
        if let Some(r) = st["reason"].as_str() {
            state.push_str(&format!(" ({r})"));
        }
        if let Some(msg) = st["message"].as_str() {
            state.push_str(&format!(": {}", sanitize_log_text(msg)));
        }
        writeln!(self.out, "status: {state}")?;

        if let Some(live) = app["live_deployment"].as_object() {
            let dep_id = live.get("id").and_then(Value::as_str).unwrap_or("-");
            let ver = live
                .get("version_id")
                .and_then(Value::as_str)
                .unwrap_or("-");
            let pub_at = live
                .get("published_at")
                .and_then(Value::as_str)
                .unwrap_or("-");
            let label = live
                .get("label")
                .and_then(Value::as_str)
                .map(|l| format!(" \"{}\"", sanitize_log_text(l)))
                .unwrap_or_default();
            writeln!(
                self.out,
                "live: {dep_id} (version {ver}, published {pub_at}){label}"
            )?;
        } else {
            writeln!(self.out, "live: not live yet")?;
        }

        let previews = app["previews"].as_array().cloned().unwrap_or_default();
        if !previews.is_empty() {
            writeln!(self.out, "previews:")?;
            for p in &previews {
                let mut line = format!(
                    "  {}  {}  {}",
                    s(p, "id"),
                    s(p, "state"),
                    p["url"].as_str().unwrap_or("-")
                );
                if let Some(draft) = p["draft"].as_str() {
                    line.push_str(&format!("  draft:{draft}"));
                }
                if let Some(label) = p["label"].as_str() {
                    line.push_str(&format!("  \"{}\"", sanitize_log_text(label)));
                }
                writeln!(self.out, "{line}")?;
            }
        }

        // Best-effort extra details for editors (ignored if the caller has only `view` or the
        // server does not expose them).
        let can_edit = app["my_permissions"]["deploy"].as_bool().unwrap_or(false);
        if can_edit {
            if let Ok(approvals) = self
                .c
                .get(
                    &format!("/v1/apps/{}/approvals", app_target.id),
                    &[("status", "pending".into()), ("limit", "20".into())],
                )
                .await
            {
                let pending = approvals["items"].as_array().cloned().unwrap_or_default();
                if !pending.is_empty() {
                    writeln!(self.out, "pending publish requests:")?;
                    for a in &pending {
                        writeln!(
                            self.out,
                            "  {}  deployment {}  {}",
                            s(a, "id"),
                            s(a, "deployment_id"),
                            a["review_url"].as_str().unwrap_or("-")
                        )?;
                    }
                }
            }
            if let Ok(secrets) = self
                .c
                .get(&format!("/v1/apps/{}/secrets", app_target.id), &[])
                .await
            {
                let missing: Vec<String> = secrets["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|item| item["set"].as_bool() == Some(false))
                    .map(|item| s(item, "name"))
                    .collect();
                if !missing.is_empty() {
                    writeln!(self.out, "missing secrets: {}", missing.join(", "))?;
                }
            }
        }

        if let Some(p) = app["my_permissions"].as_object() {
            let mut yes: Vec<&str> = p
                .iter()
                .filter(|(_, v)| v.as_bool() == Some(true))
                .map(|(k, _)| k.as_str())
                .collect();
            yes.sort_unstable();
            writeln!(
                self.out,
                "you may: {}",
                if yes.is_empty() {
                    "-".into()
                } else {
                    yes.join(", ")
                }
            )?;
        }
        Ok(())
    }

    fn print_deployment_detail(&mut self, dep: &Value) -> Result<()> {
        writeln!(
            self.out,
            "deployment {} ({}, {})",
            s(dep, "id"),
            s(dep, "environment"),
            s(dep, "state")
        )?;
        if let Some(url) = dep["url"].as_str() {
            writeln!(self.out, "address: {url}")?;
        }
        if let Some(ver) = dep["version_id"].as_str() {
            writeln!(self.out, "version: {ver}")?;
        }
        if let Some(label) = dep["label"].as_str() {
            writeln!(self.out, "label: {}", sanitize_log_text(label))?;
        }
        if let Some(draft) = dep["draft"].as_str() {
            writeln!(self.out, "draft: {draft}")?;
        }
        if let Some(stages) = dep["stages"].as_array() {
            writeln!(self.out, "stages:")?;
            for st in stages {
                let mut line = format!("  {:<12} {}", s(st, "name"), s(st, "state"));
                if let Some(msg) = st["message"].as_str() {
                    line.push_str(&format!("  {}", sanitize_log_text(msg)));
                }
                if let Some(code) = st["error"]["code"].as_str() {
                    line.push_str(&format!("  [{code}]"));
                }
                writeln!(self.out, "{line}")?;
            }
        }
        if let Some(check) = dep["check"].as_object() {
            let passed = check
                .get("passed")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            writeln!(
                self.out,
                "browser check: {} ({} routes, {} console errors, {} failed requests, {} server errors)",
                if passed { "passed" } else { "failed" },
                check.get("routes").and_then(Value::as_u64).unwrap_or(0),
                check
                    .get("console_errors")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                check
                    .get("failed_requests")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                check
                    .get("server_errors")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            )?;
        }
        Ok(())
    }

    async fn app_publish(
        &mut self,
        target: &str,
        deployment: Option<&str>,
        approval: Option<&str>,
        force: bool,
        wait: bool,
        yes: bool,
    ) -> Result<()> {
        let app_target = self.resolve_app(target).await?;
        let dep_id = match deployment {
            Some(d) => d.to_string(),
            None => self.pick_single_ready_preview(&app_target).await?,
        };
        // A person's publish goes live at once: ask on a terminal, refuse in scripts without
        // --yes (docs/ux/agent-experience.md section 6, docs/ux/apps/agent-experience.md 9.7).
        if self.c.is_person() && !yes {
            self.confirm_publish(&app_target, &dep_id, force)?;
        }
        let mut body = json!({});
        if let Some(a) = approval {
            body["approval_id"] = Value::String(a.to_string());
        }
        if force {
            body["force"] = Value::Bool(true);
        }
        let dep_seg = encode_id_segment(&dep_id, "deployment ID")?;
        let publish_path = format!("/v1/apps/{}/deployments/{dep_seg}/publish", app_target.id);
        let (status, answer) = self
            .c
            .json_with_status(Method::POST, &publish_path, &[], Body::Json(body))
            .await?;

        let is_approval = status == StatusCode::ACCEPTED || answer["approval"].is_object();
        let dep = if is_approval {
            let a = &answer["approval"];
            let approval_id = s(a, "id");
            let review_url = a["review_url"].as_str().unwrap_or("-");
            if !wait {
                if self.json {
                    self.print_json(&answer)?;
                }
                return Err(approval_wait_error(&app_target.display, &dep_id, a));
            }
            if !self.json {
                let mut err = std::io::stderr().lock();
                let _ = writeln!(err, "waiting for your user to approve: {review_url}");
            }
            let decided = self
                .wait_for_approval(&app_target.id, &approval_id, a.clone())
                .await?;
            match decided["status"].as_str().unwrap_or_default() {
                "approved" => {
                    let mut retry = json!({ "approval_id": approval_id });
                    if force {
                        retry["force"] = Value::Bool(true);
                    }
                    let (_, live) = self
                        .c
                        .json_with_status(Method::POST, &publish_path, &[], Body::Json(retry))
                        .await?;
                    live
                }
                "used" => {
                    let app = self
                        .c
                        .get(&format!("/v1/apps/{}", app_target.id), &[])
                        .await?;
                    if app["live_deployment"].is_object() {
                        app["live_deployment"].clone()
                    } else {
                        self.c
                            .get(
                                &format!("/v1/apps/{}/deployments/{dep_seg}", app_target.id),
                                &[],
                            )
                            .await?
                    }
                }
                "denied" => {
                    if self.json {
                        self.print_json(&json!({ "approval": decided }))?;
                    }
                    let comment = decided["comment"]
                        .as_str()
                        .map(|c| format!(": {}", sanitize_log_text(c)))
                        .unwrap_or_default();
                    bail!("publish request {approval_id} was denied{comment}");
                }
                "expired" => {
                    if self.json {
                        self.print_json(&json!({ "approval": decided }))?;
                    }
                    bail!(
                        "publish request {approval_id} expired\nhint: run `ruum app publish {} {dep_id}` to ask again",
                        app_target.display
                    );
                }
                other => {
                    if self.json {
                        self.print_json(&json!({ "approval": decided }))?;
                    }
                    bail!("publish request {approval_id} ended in state {other}");
                }
            }
        } else {
            answer
        };

        let dep = if wait && is_moving_deployment(&dep) {
            self.wait_for_deployment(&app_target.id, dep).await?
        } else {
            dep
        };
        if dep["state"] == "failed" {
            if self.json {
                self.print_json(&dep)?;
            }
            return Err(deployment_failure_error(&dep));
        }
        if self.json {
            return self.print_json(&dep);
        }
        let ver = dep["version_id"].as_str().unwrap_or("-");
        writeln!(
            self.out,
            "published {} (deployment {}, version {}, state {})",
            app_target.display,
            s(&dep, "id"),
            ver,
            s(&dep, "state")
        )?;
        if let Some(url) = dep["url"].as_str() {
            writeln!(self.out, "address: {url}")?;
        }
        if force {
            writeln!(
                self.out,
                "note: this rollback keeps the database schema as it is (migrations are forward-only)"
            )?;
        }
        Ok(())
    }

    fn confirm_publish(&mut self, app_target: &AppTarget, dep_id: &str, force: bool) -> Result<()> {
        let what = if force {
            format!("roll back {} to deployment {dep_id}", app_target.display)
        } else {
            format!("publish deployment {dep_id} of {}", app_target.display)
        };
        self.confirm(
            &what,
            "pass --yes to publish without asking",
            "publish cancelled",
        )
    }

    /// Asks on a terminal; without one it is a usage error with `hint`.
    fn confirm(&mut self, what: &str, hint: &str, cancelled: &str) -> Result<()> {
        let interactive =
            !self.json && std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
        if !interactive {
            return Err(
                ExitError::usage(format!("{what}: needs confirmation\nhint: {hint}")).into(),
            );
        }
        {
            let mut err = std::io::stderr().lock();
            write!(err, "{what}? [y/N] ")?;
            err.flush()?;
        }
        let mut line = String::new();
        std::io::stdin()
            .read_line(&mut line)
            .context("read the answer from stdin")?;
        if matches!(line.trim(), "y" | "Y" | "yes" | "Yes") {
            Ok(())
        } else {
            bail!("{cancelled}")
        }
    }

    async fn pick_single_ready_preview(&mut self, app_target: &AppTarget) -> Result<String> {
        let app = self
            .c
            .get(&format!("/v1/apps/{}", app_target.id), &[])
            .await?;
        let ready: Vec<String> = app["previews"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| p["state"] == "ready")
            .filter_map(|p| p["id"].as_str().map(str::to_string))
            .collect();
        match ready.as_slice() {
            [one] => Ok(one.clone()),
            [] => bail!(
                "{} has no ready preview to publish\nhint: deploy one first with `ruum app deploy {} .`",
                app_target.display,
                app_target.display
            ),
            many => bail!(
                "{} has {} ready previews ({})\nhint: pass the deployment ID: `ruum app publish {} <deployment_id>`",
                app_target.display,
                many.len(),
                many.join(", "),
                app_target.display
            ),
        }
    }

    async fn wait_for_approval(
        &mut self,
        app_id: &str,
        approval_id: &str,
        mut approval: Value,
    ) -> Result<Value> {
        let approval_seg = encode_id_segment(approval_id, "approval ID")?;
        let path = format!("/v1/apps/{app_id}/approvals/{approval_seg}");
        for round in 0..MAX_WAIT_ROUNDS {
            if approval["status"].as_str() != Some("pending") {
                return Ok(approval);
            }
            let started_at = Instant::now();
            approval = self.c.get(&path, &[("wait", "30".into())]).await?;
            if approval["status"].as_str() == Some("pending")
                && round > 0
                && started_at.elapsed() < Duration::from_millis(200)
            {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
        bail!(
            "timed out waiting for approval {approval_id}\nhint: once approved, run `ruum app publish {app_id} {} --approval {approval_id}`",
            s(&approval, "deployment_id")
        );
    }

    async fn app_logs(&mut self, target: &str, args: LogArgs) -> Result<()> {
        let app_target = self.resolve_app(target).await?;
        let now = OffsetDateTime::now_utc();
        let mut since = args
            .since
            .as_deref()
            .map(|v| parse_time_arg(v, now))
            .transpose()?;
        let until = args
            .until
            .as_deref()
            .map(|v| parse_time_arg(v, now))
            .transpose()?;
        let path = format!("/v1/apps/{}/logs", app_target.id);

        if !args.follow {
            let q = build_log_query(
                &args,
                since.as_deref(),
                until.as_deref(),
                args.cursor.as_deref(),
            );
            let page = self.c.get(&path, &q).await?;
            if self.json {
                return self.print_json(&page);
            }
            let items = page["items"].as_array().cloned().unwrap_or_default();
            if items.is_empty() {
                writeln!(self.out, "no log records")?;
            } else {
                for rec in &items {
                    writeln!(self.out, "{}", format_log_record(rec))?;
                }
            }
            if let Some(cursor) = page["next_cursor"].as_str() {
                writeln!(self.out, "more records (next cursor {cursor})")?;
            }
            return Ok(());
        }

        let mut seen: HashSet<String> = HashSet::new();
        let mut seen_order: VecDeque<String> = VecDeque::new();
        loop {
            // One poll reads every page of the records since the last poll (the cursor is bound
            // to the same filter, so every page holds only new records), up to a cap. Without a
            // start time the first poll reads one page, like `tail`.
            let mut items: Vec<Value> = Vec::new();
            let mut cursor: Option<String> = None;
            let mut pages = 0usize;
            loop {
                let q =
                    build_log_query(&args, since.as_deref(), until.as_deref(), cursor.as_deref());
                let page = self.c.get(&path, &q).await?;
                pages += 1;
                items.extend(page["items"].as_array().cloned().unwrap_or_default());
                cursor = page["next_cursor"].as_str().map(str::to_string);
                if cursor.is_none() || since.is_none() {
                    break;
                }
                if pages >= LOG_FOLLOW_MAX_PAGES {
                    let _ = writeln!(
                        std::io::stderr().lock(),
                        "skipped older records: more than {} new records since the last poll; narrow with --level, --origin or --query",
                        items.len()
                    );
                    break;
                }
            }
            // The API returns newest first; print oldest first while following.
            items.reverse();
            for rec in &items {
                let key = log_dedup_key(rec);
                if !seen.insert(key.clone()) {
                    continue;
                }
                seen_order.push_back(key);
                if seen_order.len() > LOG_SEEN_CAP
                    && let Some(old) = seen_order.pop_front()
                {
                    seen.remove(&old);
                }
                if let Some(at) = rec["at"].as_str() {
                    since = Some(at.to_string());
                }
                if self.json {
                    writeln!(self.out, "{}", serde_json::to_string(rec)?)?;
                } else {
                    writeln!(self.out, "{}", format_log_record(rec))?;
                }
            }
            self.out.flush()?;
            tokio::time::sleep(LOG_FOLLOW_POLL).await;
        }
    }
}

struct LogArgs {
    query: Option<String>,
    level: Option<LogLevelArg>,
    origin: Option<LogOriginArg>,
    deployment: Option<String>,
    trace: Option<String>,
    since: Option<String>,
    until: Option<String>,
    limit: u32,
    cursor: Option<String>,
    follow: bool,
}

fn build_log_query(
    args: &LogArgs,
    since: Option<&str>,
    until: Option<&str>,
    cursor: Option<&str>,
) -> Vec<(&'static str, String)> {
    let mut q = vec![("limit", args.limit.to_string())];
    if let Some(ref text) = args.query {
        q.push(("q", text.clone()));
    }
    if let Some(level) = args.level {
        q.push(("level", level.as_str().to_string()));
    }
    if let Some(origin) = args.origin {
        q.push(("origin", origin.as_str().to_string()));
    }
    if let Some(ref dep) = args.deployment {
        q.push(("deployment_id", dep.clone()));
    }
    if let Some(ref trace) = args.trace {
        q.push(("trace_id", trace.clone()));
    }
    if let Some(s) = since {
        q.push(("since", s.to_string()));
    }
    if let Some(u) = until {
        q.push(("until", u.to_string()));
    }
    if let Some(c) = cursor {
        q.push(("cursor", c.to_string()));
    }
    q
}

fn log_dedup_key(rec: &Value) -> String {
    format!(
        "{}|{}|{}|{}|{}",
        rec["at"].as_str().unwrap_or_default(),
        rec["level"].as_str().unwrap_or_default(),
        rec["origin"].as_str().unwrap_or_default(),
        rec["trace_id"].as_str().unwrap_or_default(),
        rec["message"].as_str().unwrap_or_default(),
    )
}

fn is_moving_deployment(dep: &Value) -> bool {
    matches!(dep["state"].as_str(), Some("pending" | "running"))
}

fn stage_label(stage: &Value) -> String {
    let name = stage["name"].as_str().unwrap_or("working");
    if name == "build"
        && stage["state"].as_str() == Some("pending")
        && stage["error"]["code"].as_str() == Some("workspace_limit_reached")
    {
        return "waiting for a build slot".into();
    }
    match name {
        "unpack" => "reading files".into(),
        "validate" => "checking app.yaml".into(),
        "bindings" => "checking bindings".into(),
        "build" => "building".into(),
        "test" => "running tests".into(),
        "migrations" => "running migrations".into(),
        "image" => "preparing files".into(),
        "start" => "starting".into(),
        "check" => "trying it in a browser".into(),
        "switch" => "switching traffic".into(),
        other => other.to_string(),
    }
}

/// One-line human summary of a deployment's stage progress.
pub fn stage_progress_line(dep: &Value) -> String {
    let stages = dep["stages"].as_array();
    let mut parts: Vec<String> = Vec::new();
    if let Some(list) = stages {
        for st in list {
            match st["state"].as_str() {
                Some("done") => parts.push(format!("{}...", stage_label(st))),
                Some("running") => {
                    parts.push(format!("{}...", stage_label(st)));
                    return parts.join(" ");
                }
                Some("failed") => {
                    parts.push(format!("{}: failed", stage_label(st)));
                    return parts.join(" ");
                }
                Some("pending") => {
                    parts.push(format!("{}...", stage_label(st)));
                    return parts.join(" ");
                }
                _ => {}
            }
        }
    }
    let state = dep["state"].as_str().unwrap_or("working");
    if parts.is_empty() {
        state.to_string()
    } else {
        parts.push(state.to_string());
        parts.join(" ")
    }
}

fn emit_progress(last: &mut String, printed: &mut bool, is_tty: bool, line: &str) {
    if line == last {
        return;
    }
    let mut err = std::io::stderr().lock();
    if is_tty {
        let _ = write!(err, "\r\x1b[2K{line}");
        let _ = err.flush();
    } else {
        let _ = writeln!(err, "{line}");
    }
    *last = line.to_string();
    *printed = true;
}

fn print_stage_warnings(dep: &Value) {
    let mut err = std::io::stderr().lock();
    for st in dep["stages"].as_array().into_iter().flatten() {
        if st["state"].as_str() == Some("done") && st["error"].is_object() {
            let name = st["name"].as_str().unwrap_or("stage");
            let msg = st["message"]
                .as_str()
                .map(sanitize_log_text)
                .unwrap_or_else(|| s(&st["error"], "code"));
            let hint = st["error"]["hint"]
                .as_str()
                .map(|h| format!(" (hint: {})", sanitize_log_text(h)))
                .unwrap_or_default();
            let _ = writeln!(err, "warning ({name}): {msg}{hint}");
        }
    }
}

fn deployment_failure_error(dep: &Value) -> anyhow::Error {
    if let Some(st) = dep["stages"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| s["state"].as_str() == Some("failed"))
    {
        let stage_name = st["name"].as_str().unwrap_or("deploy");
        let err_obj = &st["error"];
        let code = err_obj["code"]
            .as_str()
            .unwrap_or("deployment_failed")
            .to_string();
        let message = st["message"]
            .as_str()
            .map(sanitize_log_text)
            .unwrap_or_else(|| format!("stage {stage_name} failed"));
        let hint = err_obj["hint"].as_str().map(str::to_string);
        let details = err_obj.get("details").filter(|d| !d.is_null()).cloned();
        return ApiError {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            code,
            message,
            hint,
            details,
            reference: None,
            retry_after: None,
        }
        .into();
    }
    anyhow!(
        "deployment {} failed\nhint: check `ruum app status` or logs for details",
        s(dep, "id")
    )
}

fn approval_wait_error(app_display: &str, dep_id: &str, approval: &Value) -> anyhow::Error {
    let approval_id = s(approval, "id");
    let review_url = approval["review_url"].as_str().unwrap_or("-");
    let mut msg = format!("waiting for your user to approve: {review_url}");
    msg.push_str(&format!("\napproval: {approval_id}"));
    if let Some(exp) = approval["expires_at"].as_str() {
        msg.push_str(&format!(" (expires {exp})"));
    }
    if let Some(missing) = approval["changes"]["secrets_missing"].as_array() {
        let names: Vec<&str> = missing.iter().filter_map(Value::as_str).collect();
        if !names.is_empty() {
            msg.push_str(&format!(
                "\nmissing secrets: {} (ask your user to enter them in the web UI)",
                names.join(", ")
            ));
        }
    }
    msg.push_str(&format!(
        "\nhint: once approved, run `ruum app publish {app_display} {dep_id} --approval {approval_id}` (or pass --wait)"
    ));
    ExitError::waiting_for_approval(msg).into()
}

/// Parses an RFC 3339 timestamp or a relative duration (`30s`, `15m`, `1h`, `7d`) into an
/// RFC 3339 UTC timestamp string.
pub fn parse_time_arg(input: &str, now: OffsetDateTime) -> Result<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        bail!("time must not be empty");
    }
    if OffsetDateTime::parse(trimmed, &Rfc3339).is_ok() {
        return Ok(trimmed.to_string());
    }
    if trimmed.is_ascii() && trimmed.len() >= 2 {
        let (num_part, unit) = trimmed.split_at(trimmed.len() - 1);
        if let Ok(n) = num_part.parse::<i64>()
            && n > 0
        {
            let mult = match unit {
                "s" => Some(1i64),
                "m" => Some(60),
                "h" => Some(3600),
                "d" => Some(86_400),
                _ => None,
            };
            if let Some(m) = mult
                && let Some(secs) = n.checked_mul(m)
            {
                let dt = now - time::Duration::seconds(secs);
                return dt.format(&Rfc3339).context("format the computed timestamp");
            }
        }
    }
    bail!("{trimmed}: give an RFC 3339 timestamp or a relative duration like 15m, 1h or 7d")
}

/// Formats one `AppLogRecord` for people, escaping control characters in untrusted text and
/// rendering markers (`$ruum` pseudonyms / hidden values) cleanly.
pub fn format_log_record(rec: &Value) -> String {
    let at = rec["at"].as_str().unwrap_or("-");
    let level = rec["level"].as_str().unwrap_or("info").to_ascii_uppercase();
    let origin = rec["origin"].as_str().unwrap_or("-");
    let message = sanitize_log_text(rec["message"].as_str().unwrap_or_default());
    let mut line = format!("{at}  {level:<5}  {origin:<8}  {message}");
    if let Some(route) = rec["route"].as_str() {
        line.push_str(&format!("  route={}", sanitize_log_text(route)));
    }
    if let Some(fields) = rec["fields"].as_object() {
        let mut keys: Vec<&String> = fields.keys().collect();
        keys.sort();
        for k in keys {
            let v = &fields[k];
            let rendered = sanitize_log_text(&cell_text(v));
            line.push_str(&format!("  {}={}", sanitize_log_text(k), rendered));
        }
    }
    if let Some(trace) = rec["trace_id"].as_str() {
        line.push_str(&format!("  trace={trace}"));
    }
    line
}

/// Sanitizes untrusted text for terminal output: turns newlines/tabs into spaces and escapes
/// control characters (including ANSI ESC sequences) while keeping UTF-8 text intact.
pub fn sanitize_log_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        match c {
            '\n' | '\r' | '\t' => out.push(' '),
            c if c.is_control() => {
                for esc in c.escape_default() {
                    out.push(esc);
                }
            }
            c => out.push(c),
        }
    }
    out
}

fn sanitize_filename(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = s.trim_matches('-');
    if trimmed.is_empty() {
        "app".into()
    } else {
        trimmed.to_string()
    }
}

fn content_type_for_archive(path: &Path, bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x1f, 0x8b]) {
        "application/gzip"
    } else if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") {
        "application/zip"
    } else if path.extension().and_then(|e| e.to_str()) == Some("tar") {
        "application/x-tar"
    } else {
        "application/octet-stream"
    }
}

// ---------------------------------------------------------------------------- tar.gz packing

const SKIP_DIRS: &[&str] = &[".git", ".ruum", "node_modules"];
const SKIP_FILES: &[&str] = &[".DS_Store"];
/// `.env.*` files that hold examples, not secrets: these are packed.
const ENV_EXAMPLE_FILES: &[&str] = &[".env.example", ".env.sample", ".env.template"];

/// True for a local secrets file (`.env`, `.env.local`, ..., in capital or small letters) at any
/// depth. The archive is a file with versions kept for ever and readable with `view` on the parent
/// folder, so secrets never go into it: they belong in the app's secrets.
fn is_local_secrets_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    (lower == ".env" || lower.starts_with(".env.")) && !ENV_EXAMPLE_FILES.contains(&lower.as_str())
}

/// A packed local folder: the archive bytes and the local secrets files left out of it (the
/// caller names each one, so nothing is skipped silently).
#[derive(Debug)]
pub struct PackedDir {
    pub bytes: Vec<u8>,
    /// Paths relative to the folder, sorted.
    pub skipped_secrets: Vec<String>,
}

/// Packs a local directory into a deterministic POSIX ustar `.tar.gz` archive (mtime 0, uid/gid
/// 0, mode 0644, sorted paths). Refuses symbolic links, requires `app.yaml` at the root and
/// leaves out local secrets files (`.env`, `.env.*` except examples), reporting them.
pub fn pack_dir_tar_gz(dir: &Path) -> Result<PackedDir> {
    let meta = std::fs::metadata(dir).with_context(|| format!("read {}", dir.display()))?;
    if !meta.is_dir() {
        bail!("{}: not a directory", dir.display());
    }
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let mut skipped_secrets: Vec<String> = Vec::new();
    let mut stack: Vec<(PathBuf, String, usize)> = vec![(dir.to_path_buf(), String::new(), 0)];
    while let Some((cur, prefix, depth)) = stack.pop() {
        let entries = std::fs::read_dir(&cur).with_context(|| format!("read {}", cur.display()))?;
        for entry in entries {
            let entry = entry.with_context(|| format!("read entry in {}", cur.display()))?;
            let os_name = entry.file_name();
            let Some(name) = os_name.to_str() else {
                bail!("{}: file name is not valid UTF-8", entry.path().display());
            };
            let rel = if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix}/{name}")
            };
            let ft = entry
                .file_type()
                .with_context(|| format!("stat {}", entry.path().display()))?;
            if !ft.is_dir() && is_local_secrets_file(name) {
                skipped_secrets.push(rel);
                continue;
            }
            if ft.is_symlink() {
                if SKIP_DIRS.contains(&name) || SKIP_FILES.contains(&name) {
                    continue;
                }
                bail!(
                    "{rel}: symbolic links are not allowed in a deployment archive\nhint: replace the link with the file itself"
                );
            }
            if ft.is_dir() {
                if SKIP_DIRS.contains(&name) {
                    continue;
                }
                if depth + 1 > MAX_PACK_DEPTH {
                    bail!("{rel}: folder nesting exceeds {MAX_PACK_DEPTH} levels");
                }
                stack.push((entry.path(), rel, depth + 1));
            } else if ft.is_file() {
                if SKIP_FILES.contains(&name) {
                    continue;
                }
                if rel.len() > MAX_ARCHIVE_PATH_BYTES {
                    bail!("{rel}: path is longer than {MAX_ARCHIVE_PATH_BYTES} bytes");
                }
                files.push((rel, entry.path()));
            } else {
                bail!("{rel}: special files cannot be packed into a deployment archive");
            }
        }
    }
    if !files.iter().any(|(rel, _)| rel == "app.yaml") {
        bail!(
            "{}: no app.yaml at the root of the folder\nhint: add app.yaml (for example `runtime: static`)",
            dir.display()
        );
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    skipped_secrets.sort();

    let mut gz = GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), Compression::default());
    for (rel, full) in &files {
        let data = read_regular_file(full)?;
        write_tar_entry(&mut gz, rel, &data)?;
    }
    gz.write_all(&[0u8; 1024])?;
    let bytes = gz.finish().context("finish gzip archive")?;
    Ok(PackedDir {
        bytes,
        skipped_secrets,
    })
}

/// Reads a file of the folder. The open file must be the regular file that has this name, never
/// the target of a symbolic link.
fn read_regular_file(path: &Path) -> Result<Vec<u8>> {
    use std::io::Read as _;
    let named =
        std::fs::symlink_metadata(path).with_context(|| format!("stat {}", path.display()))?;
    if !named.file_type().is_file() {
        bail!("{}: not a regular file", path.display());
    }
    let mut f = std::fs::File::open(path).with_context(|| format!("read {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let open = f
            .metadata()
            .with_context(|| format!("stat {}", path.display()))?;
        if (named.dev(), named.ino()) != (open.dev(), open.ino()) {
            bail!(
                "{}: the file changed while it was packed\nhint: run the command again",
                path.display()
            );
        }
    }
    let mut data = Vec::new();
    f.read_to_end(&mut data)
        .with_context(|| format!("read {}", path.display()))?;
    Ok(data)
}

fn write_tar_entry<W: std::io::Write>(w: &mut W, path: &str, data: &[u8]) -> Result<()> {
    const ZERO_BLOCK: [u8; 512] = [0u8; 512];
    let (prefix, name) = match split_ustar(path) {
        Some(pair) => pair,
        None => {
            // Emit a GNU long name ('L') header supported by `ruum_core::apps::archive`.
            let long_bytes = path.as_bytes();
            let lh = tar_header("", "././@LongLink", b'L', long_bytes.len() as u64)?;
            w.write_all(&lh)?;
            w.write_all(long_bytes)?;
            let pad = (512 - long_bytes.len() % 512) % 512;
            if pad > 0 {
                w.write_all(&ZERO_BLOCK[..pad])?;
            }
            let truncated = truncate_utf8(path, 100);
            ("", truncated)
        }
    };
    let h = tar_header(prefix, name, b'0', data.len() as u64)?;
    w.write_all(&h)?;
    w.write_all(data)?;
    let pad = (512 - data.len() % 512) % 512;
    if pad > 0 {
        w.write_all(&ZERO_BLOCK[..pad])?;
    }
    Ok(())
}

fn tar_header(prefix: &str, name: &str, typeflag: u8, size: u64) -> Result<[u8; 512]> {
    let mut h = [0u8; 512];
    h[..name.len()].copy_from_slice(name.as_bytes());
    put_octal(&mut h[100..108], 0o644)?;
    put_octal(&mut h[108..116], 0)?;
    put_octal(&mut h[116..124], 0)?;
    put_octal(&mut h[124..136], size)?;
    put_octal(&mut h[136..148], 0)?;
    h[156] = typeflag;
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
    h[148..156].copy_from_slice(b"        ");
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    let chk = format!("{sum:06o}\0 ");
    h[148..156].copy_from_slice(chk.as_bytes());
    Ok(h)
}

fn put_octal(field: &mut [u8], v: u64) -> Result<()> {
    let digits = field.len() - 1;
    let s = format!("{v:0digits$o}");
    if s.len() > digits {
        bail!("{v} is too large for the header of a tar archive");
    }
    field[..s.len()].copy_from_slice(s.as_bytes());
    field[digits] = 0;
    Ok(())
}

fn split_ustar(path: &str) -> Option<(&str, &str)> {
    if path.len() <= 100 {
        return Some(("", path));
    }
    for (i, c) in path.char_indices() {
        if c == '/' && i > 0 && i <= 155 && path.len() - i - 1 <= 100 {
            return Some((&path[..i], &path[i + 1..]));
        }
    }
    None
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Cli;
    use clap::Parser as _;

    #[test]
    fn app_commands_parse() {
        Cli::try_parse_from(["ruum", "app", "create", "/Projects/planner"]).unwrap();
        Cli::try_parse_from([
            "ruum",
            "app",
            "create",
            "/Projects",
            "Garden planner",
            "--access",
            "public",
            "--reuse-retired-address",
        ])
        .unwrap();
        Cli::try_parse_from([
            "ruum",
            "app",
            "deploy",
            "/Projects/planner",
            "./dist",
            "--label",
            "Fix map",
            "--draft",
            "map-v2",
            "--wait",
        ])
        .unwrap();
        Cli::try_parse_from([
            "ruum",
            "app",
            "deploy",
            "/Projects/planner",
            "--from-folder",
            "/Projects/site",
            "--no-wait",
        ])
        .unwrap();
        assert!(
            Cli::try_parse_from([
                "ruum",
                "app",
                "deploy",
                "/Projects/planner",
                "--wait",
                "--no-wait",
            ])
            .is_err()
        );
        Cli::try_parse_from([
            "ruum",
            "app",
            "status",
            "/Projects/planner",
            "--deployment",
            "00000000-0000-7000-8000-000000000001",
            "--wait",
        ])
        .unwrap();
        Cli::try_parse_from([
            "ruum",
            "app",
            "publish",
            "/Projects/planner",
            "00000000-0000-7000-8000-000000000001",
            "--approval",
            "00000000-0000-7000-8000-000000000002",
            "--force",
            "--wait",
            "--yes",
        ])
        .unwrap();
        Cli::try_parse_from([
            "ruum",
            "app",
            "logs",
            "/Projects/planner",
            "--preview",
            "00000000-0000-7000-8000-000000000001",
            "--level",
            "error",
            "--origin",
            "backend",
            "--since",
            "1h",
            "--query",
            "order",
            "--follow",
        ])
        .unwrap();
        for extra in ["--cursor", "--until"] {
            assert!(
                Cli::try_parse_from(["ruum", "app", "logs", "/p", "--follow", extra, "x"]).is_err(),
                "{extra} conflicts with --follow"
            );
        }
    }

    #[test]
    fn relative_and_absolute_times_parse() {
        let now = OffsetDateTime::parse("2026-12-08T15:00:00Z", &Rfc3339).unwrap();
        assert_eq!(
            parse_time_arg("2026-12-08T10:00:00Z", now).unwrap(),
            "2026-12-08T10:00:00Z"
        );
        assert_eq!(parse_time_arg("30s", now).unwrap(), "2026-12-08T14:59:30Z");
        assert_eq!(parse_time_arg("15m", now).unwrap(), "2026-12-08T14:45:00Z");
        assert_eq!(parse_time_arg("1h", now).unwrap(), "2026-12-08T14:00:00Z");
        assert_eq!(parse_time_arg("7d", now).unwrap(), "2026-12-01T15:00:00Z");
        assert!(parse_time_arg("0h", now).is_err());
        assert!(parse_time_arg("yesterday", now).is_err());
        assert!(parse_time_arg("ä", now).is_err());
    }

    #[test]
    fn log_lines_escape_control_characters_and_show_markers() {
        assert_eq!(
            sanitize_log_text("hello\nworld\x1b[31mred"),
            "hello world\\u{1b}[31mred"
        );
        let rec = json!({
            "at": "2026-12-08T14:22:05Z",
            "level": "error",
            "origin": "backend",
            "message": "order 1832 failed for <person 8f3a91>",
            "fields": {
                "customer": {"$ruum": "pseudonym", "id": "p_8f3a91aabbcc"},
                "api_key": {"$ruum": "hidden", "class": "secret"},
                "order_id": 1832
            },
            "route": "/orders",
            "trace_id": "0123456789abcdef0123456789abcdef"
        });
        let line = format_log_record(&rec);
        assert!(line.contains("ERROR"), "{line}");
        assert!(line.contains("backend"), "{line}");
        assert!(line.contains("<pseudonym p_8f3a91aabbcc>"), "{line}");
        assert!(line.contains("<hidden secret>"), "{line}");
        assert!(line.contains("order_id=1832"), "{line}");
        assert!(line.contains("route=/orders"), "{line}");
        assert!(
            line.contains("trace=0123456789abcdef0123456789abcdef"),
            "{line}"
        );
    }

    #[test]
    fn stage_progress_formats_active_and_settled_states() {
        let running = json!({
            "state": "running",
            "stages": [
                {"name": "unpack", "state": "done"},
                {"name": "validate", "state": "done"},
                {"name": "build", "state": "skipped"},
                {"name": "image", "state": "running"},
                {"name": "start", "state": "pending"}
            ]
        });
        assert_eq!(
            stage_progress_line(&running),
            "reading files... checking app.yaml... preparing files..."
        );
        let waiting_slot = json!({
            "state": "running",
            "stages": [
                {"name": "unpack", "state": "done"},
                {"name": "validate", "state": "done"},
                {"name": "build", "state": "pending", "error": {"code": "workspace_limit_reached", "hint": "builds"}}
            ]
        });
        assert_eq!(
            stage_progress_line(&waiting_slot),
            "reading files... checking app.yaml... waiting for a build slot..."
        );
        let ready = json!({
            "state": "ready",
            "stages": [
                {"name": "unpack", "state": "done"},
                {"name": "validate", "state": "done"},
                {"name": "image", "state": "done"},
                {"name": "start", "state": "done"},
                {"name": "check", "state": "done"}
            ]
        });
        assert_eq!(
            stage_progress_line(&ready),
            "reading files... checking app.yaml... preparing files... starting... trying it in a browser... ready"
        );
    }

    #[test]
    fn pack_dir_requires_app_yaml_and_is_deterministic() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("index.html"), b"<h1>hi</h1>").unwrap();
        let err = pack_dir_tar_gz(dir.path()).unwrap_err();
        assert!(err.to_string().contains("app.yaml"), "{err:#}");

        std::fs::write(dir.path().join("app.yaml"), b"runtime: static\n").unwrap();
        std::fs::create_dir_all(dir.path().join(".git")).unwrap();
        std::fs::write(dir.path().join(".git/HEAD"), b"ref: refs/heads/main\n").unwrap();
        std::fs::create_dir_all(dir.path().join("node_modules/pkg")).unwrap();
        std::fs::write(dir.path().join("node_modules/pkg/index.js"), b"1").unwrap();

        std::fs::write(dir.path().join(".env"), b"KEY=live\n").unwrap();
        std::fs::write(dir.path().join(".env.example"), b"KEY=\n").unwrap();
        std::fs::create_dir_all(dir.path().join("api")).unwrap();
        std::fs::write(dir.path().join("api/.env.production"), b"KEY=live\n").unwrap();
        std::fs::write(dir.path().join("api/.envrc"), b"x").unwrap();

        let a = pack_dir_tar_gz(dir.path()).unwrap();
        let b = pack_dir_tar_gz(dir.path()).unwrap();
        assert_eq!(a.bytes, b.bytes, "archive bytes must be deterministic");
        assert!(a.bytes.starts_with(&[0x1f, 0x8b]), "gzip header");
        assert_eq!(a.skipped_secrets, vec![".env", "api/.env.production"]);

        let mut raw = Vec::new();
        std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&a.bytes[..]), &mut raw)
            .unwrap();
        let has = |name: &str| raw.windows(name.len()).any(|w| w == name.as_bytes());
        assert!(!has("KEY=live"), "no secrets file content in the archive");
        assert!(has(".env.example"), "example env files are packed");
        assert!(has("api/.envrc"), "only .env and .env.* are secrets files");
    }

    #[test]
    fn local_secrets_files_match_case_insensitively() {
        for skipped in [
            ".env",
            ".ENV",
            ".Env",
            ".env.local",
            ".Env.local",
            ".ENV.PRODUCTION",
            ".env.staging",
        ] {
            assert!(
                is_local_secrets_file(skipped),
                "{skipped} must be skipped as a local secrets file"
            );
        }
        for kept in [
            ".env.example",
            ".ENV.EXAMPLE",
            ".Env.Sample",
            ".env.TEMPLATE",
            ".envrc",
            "env",
            "app.yaml",
        ] {
            assert!(
                !is_local_secrets_file(kept),
                "{kept} must stay in the deployment archive"
            );
        }
    }

    #[test]
    fn pack_dir_skips_mixed_case_secrets_and_reports_them() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("app.yaml"), b"runtime: static\n").unwrap();
        std::fs::write(dir.path().join("index.html"), b"<h1>ok</h1>").unwrap();
        std::fs::write(dir.path().join(".ENV"), b"SECRET=one\n").unwrap();
        std::fs::write(dir.path().join(".ENV.EXAMPLE"), b"KEY=\n").unwrap();
        std::fs::create_dir_all(dir.path().join("api")).unwrap();
        std::fs::write(dir.path().join("api/.Env.local"), b"SECRET=two\n").unwrap();

        let packed = pack_dir_tar_gz(dir.path()).unwrap();
        assert_eq!(packed.skipped_secrets, vec![".ENV", "api/.Env.local"]);

        let mut raw = Vec::new();
        std::io::Read::read_to_end(
            &mut flate2::read::GzDecoder::new(&packed.bytes[..]),
            &mut raw,
        )
        .unwrap();
        let has = |needle: &str| raw.windows(needle.len()).any(|w| w == needle.as_bytes());
        assert!(!has("SECRET=one"));
        assert!(!has("SECRET=two"));
        assert!(has("app.yaml"));
        assert!(has("index.html"));
        assert!(has(".ENV.EXAMPLE"));
    }

    #[test]
    fn a_number_that_does_not_fit_the_tar_header_is_refused() {
        let max = (1u64 << 33) - 1;
        assert_eq!(
            &tar_header("", "a", b'0', max).unwrap()[124..136],
            b"77777777777\0"
        );
        assert!(tar_header("", "a", b'0', max + 1).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn only_regular_files_are_read_for_the_archive() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("real.txt");
        let link = dir.path().join("link.txt");
        std::fs::write(&target, b"hello").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(read_regular_file(&target).unwrap(), b"hello");
        assert!(read_regular_file(&link).is_err());
        assert!(read_regular_file(dir.path()).is_err());
    }
}
