# `ruum` CLI

The command line client for Ruum (`crates/ruum-cli`). It talks to the Ruum REST API as an agent (with an agent API key) or as a person (with an access token).

## Authentication and configuration

| Flag | Environment variable | Default | Purpose |
|---|---|---|---|
| `--url` | `RUUM_URL` | saved URL, else `https://ruum.localhost` | Ruum API base URL (`http://` is allowed only for loopback and `*.localhost`). |
| `--api-key` | `RUUM_API_KEY` | — | Agent API key (`ruum_agent_...`). Exchanged for short-lived tokens; not saved. |
| `--token` | `RUUM_TOKEN` | — | Person's access token, sent as-is and never saved (conflicts with `--api-key`). |
| `--tenant` | `RUUM_TENANT` | home space (for `--token`) | Tenant (space) ID sent in `Ruum-Tenant`. Agent keys are bound to their space. |
| `--credentials` | `RUUM_CREDENTIALS` | `~/.config/ruum/credentials.json` | Saved credentials file (on Unix mode `0600` in a folder with mode `0700`). The default folder comes from `XDG_CONFIG_HOME` or `HOME`, on Windows then from `APPDATA` or `USERPROFILE`; when none is set, name the file. |
| `--json` | — | off | Print the server's JSON on stdout instead of human text. |

Sign in once with an agent key:

```sh
ruum login --url https://ruum.localhost --key ruum_agent_...
ruum whoami
ruum logout
```

Tokens and API keys are never printed by any command. The CLI follows no redirects. It has no limit for the total time of a transfer: a large upload or download on a slow line goes on while data moves. It stops when the server sends nothing for 150 seconds; while a request body is sent, the wait is longer by one second for each KiB.

## Web apps (`ruum app`)

An app is addressed by its path from the space root (`/Projects/planner`) or by its node ID.

- **`ruum app create <path> [name]`** (`--access platform|public`, `--rename`, `--reuse-retired-address`)
  Creates a web app node in a folder. Accepts either `/Projects/planner` or `/Projects "Garden planner"`.
- **`ruum app deploy <app> [dir|archive]`** (`--from-folder <remote>`, `--from-file <remote> [--version <id>]`, `--label <text>`, `--draft <name>`, `--wait`, `--no-wait`)
  Packs a local directory (default `.`) into a deterministic `.tar.gz` (skipping `.git`, `.ruum`, `node_modules`, `.DS_Store`; leaving out local secrets files `.env` and `.env.*` in capital or small letters at any depth, except `.env.example`, `.env.sample` and `.env.template`, and naming each on stderr, because the archive is kept with all its versions and readable by everyone with `view` on the parent folder: put secrets in the app's secrets instead; refusing symbolic links; requiring `app.yaml` at the root), uploads it to `<parent>/.ruum/<slug>.tar.gz` as a new version (`coalesce: false`), starts a preview deployment, and waits with stage progress on stderr unless `--no-wait` is given. On success, stdout prints the preview URL and deployment ID.
- **`ruum app status <app>`** (`--deployment <id> [--wait]`)
  Shows the app's address, access setting, status, live deployment, ready previews, pending publish requests, missing secrets, and your permissions. Pass `--deployment <id>` to inspect a single deployment's stages and browser check.
- **`ruum app publish <app> [deployment]`** (`--approval <id>`, `--force`, `--wait`, `--yes`)
  Publishes a ready preview (or rolls back to an older live deployment; `--force` rolls back across forward-only migrations while keeping the current database schema). If `[deployment]` is omitted and the app has one ready preview, that preview is selected.
  - A person's publish goes live at once. On a terminal the CLI asks first (`[y/N]`); in scripts (no terminal, or with `--json`) it needs `--yes`, else it fails with exit code **2**.
  - An agent receives a pending approval request: without `--wait`, the CLI prints the `review_url` on stderr (and JSON on stdout with `--json`) and exits with code **6**. With `--wait`, it long-polls `getAppApproval?wait=30` and completes the publish once approved.
- **`ruum app logs <app>`** (`-q/--query`, `--level`, `--origin`, `--deployment`/`--preview`, `--trace`, `--since`, `--until`, `--limit`, `--cursor`, `-f/--follow`)
  Searches backend, frontend, and platform logs (needs `edit`). `--since` and `--until` accept RFC 3339 timestamps or relative durations (`30s`, `15m`, `1h`, `7d`). Personal fields render as `<pseudonym ...>`, secrets as `<hidden secret>`, and control characters in untrusted log text are escaped. `--follow` polls every 5 seconds and reads every page of new records (up to 10 pages per poll; beyond that it says on stderr that older records were skipped). `--cursor` and `--until` do not go with `--follow`. With `--follow --json`, prints one `AppLogRecord` per line (NDJSON).
- **`ruum app events subscriptions <app>`**, **`ruum app events deliveries <app> <subscription>`** (`--state`, `--limit`, `--cursor`)
  Show the events that the app receives from other apps: how many wait, how many Ruum gave up and why, and each delivery (needs `edit`). The content of an event is never shown.
- **`ruum app events redeliver <app> <subscription>`** and **`ruum app events discard <app> <subscription>`** (`--delivery <id>` more than once, or `--all`; `--yes`)
  Send undelivered events again, or delete them. For people with `manage` only. One call takes at most 1000 events; run it again while it says that there are more.
- **`ruum app events replay <app> <subscription>`** (`--from <time>`, `--to <time>`, `--dry-run`, `--yes`)
  Sends the events of a time range again that the app got in the last 7 days, with the same IDs. `--dry-run` only counts them. For people with `manage` only.
  - The app can do a real action again, so these three ask on a terminal, and need `--yes` in scripts.

## Files and databases

- Files: `ruum ls`, `ruum mkdir`, `ruum upload`, `ruum download`, `ruum mv`, `ruum rm`, `ruum versions`, `ruum share`, `ruum changes`, `ruum agents`.
  - `ruum download <remote> [local]` writes to stdout only when `-` is given explicitly as `[local]`. Without `[local]`, or when it is a folder, the file gets its remote name. That name must be valid for one file on your system (no `/` or control characters; on Windows also no `\` or `:`, no dot or space at the end, no device name); else give a local file name. A download goes to a temporary file beside the target, which gets the final name at the end.
  - Remote paths cannot contain `..` segments.
- Databases: `ruum db create|show|manifest|schema|query|queries|columns|suggest|confirm|grants|grant|revoke`.

## Exit codes

| Code | Meaning |
|---|---|
| `0` | Success |
| `1` | API or runtime error (stage failure, validation error, conflict, 5xx) |
| `2` | Usage error (bad flags or arguments) |
| `3` | Not signed in or invalid/disabled credentials |
| `4` | Permission denied, scope exceeded, user required, or write grant required |
| `5` | Not found |
| `6` | Waiting for a person to approve (agent publish without `--wait`) |
