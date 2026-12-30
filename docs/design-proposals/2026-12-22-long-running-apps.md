# Design: apps that hold connections, and Python

> **Status: proposal of 2026-12-22, not decided and not built, except where a decision record says so.** Backlog T-460, T-461, P-242, P-243, T-459, T-458.
> `docs/DESIGN.md` and `docs/STEP3.md` win where they differ. Card IDs are placeholders and numbers are first guesses.
> "Panel" files are the working files of the agents and are not in this repository. The steps that show how an
> open security fault can be used were left out here; they are in the panel copy.

Written 2026-12-22 on `origin/main` = `3ab39b5a`, read-only. Nothing was built, run or measured.
Sources: the panel's backlog draft of 2026-12-22, items 1 to 5, card R-4, backlog I613-12, I6-15, P-85, P-86, D5-1,
B1D-D3, T-233, P-167, and the code. "Confirmed" means followed in code. Every number is
**provisional**. Card IDs `LR-n` are placeholders; the integration gives the real ones.
Corrected by a critic on the same day: section 13 lists each change and what stays open.

## 0. Summary

| Topic | Choice |
|---|---|
| App sleeps under an open connection | The gateway reports real data traffic to the core at most once a minute. Heartbeats do not count. A report never starts an app. |
| Always-on | The instance keeps its 15 minute idle timer. A keeper in the core touches it while its deployment is live. So a forgotten instance ends by itself. |
| Retired instances | The release stops the old instance within about 70 s; a database-driven sweep is the second line, the idle timer the third. |
| Long runs and database passwords | An instance with a database is replaced between 20 h and 23 h, before its 24 h password ends. |
| WebSockets from non-browsers | Allowed on public apps when the handshake has neither `Origin` nor `Cookie`. No manifest switch. |
| Rate limits per client | `Ruum-Client`, a daily pseudonym, only for anonymous visitors and only for apps that ask for it. |
| Python | `python3.13` on a Debian slim base, `pip` from a hash-locked `requirements.txt`, wheels only. |
| Builds without a path to the core | A small build relay stands between build pods and the core, for both runtimes. |

### New findings on the way

| ID | Severity | State | Finding |
|---|---|---|---|
| F-1 | High (latent on staging) | Confirmed by reading | An app with a database that first started more than 24 h ago gets an expired password, also when it wakes |
| F-2 | Medium | Confirmed by reading | A long HTTP answer (SSE, streaming) is never checked again: a removed person keeps receiving it |
| F-3 | Medium | Confirmed by reading | The workspace limit stops counting an app that lives on one open connection |

**F-1.** `binding_env_for_start` (`ruum-core/src/apps/bindings/database.rs:752-845`) makes a password
of 24 h. The text there says it is issued "at each start and each wake from zero". A wake does not
call it: `apps/sandboxes.rs:1050` calls `driver.wake`, and the Kubernetes driver starts the new pod
with `begin_run(&rec, None)` (`ruum-runtime/src/kube/mod.rs:4166`), so with the values sealed at the
first start. The Docker driver's wake (`driver.rs:2504-2552`) makes a new token, but no new password. *Scenario:* an app starts on Monday, sleeps, and is opened on Wednesday. It starts, its
health path passes, and every new database connection fails. Nothing repairs it except a new
deployment or a secret change. An app that is busy for more than 24 h fails in the same way when its
pool opens a connection. The server's Kubernetes wiring has no pooler route yet
(`wiring.rs:541-553`), so I expect no such app on staging today. Fix it before database apps go
there: card LR-1.

**F-2.** `proxy.rs` `send` passes a normal answer on (`:681`) with no recheck; only `splice` rechecks
(`:854`). STEP3 promises that a removed role stops within 5 s. Card LR-3.

**F-3.** `mark_active` runs only in `ready` (`sandboxes.rs:955-960`), so only for a routed request. Card LR-2 fixes it.

**Known, and needed first** (`deep1/runtime.md`): RUNTIME-1 (after a release, running sandboxes get
no new token) and RUNTIME-2 (a sandbox that ended stays down about 15 minutes). Long-running apps meet
both every time. **Always-on must not be switched on before both are fixed.**

**Also needed first: S-86 and I6-17 (egress control).** The server refuses to start with egress control on
(`ruum-server/src/config.rs:537`), and without it the proxy refuses every sandbox and every build pod
(I613-8). So on staging today a bot cannot open its outgoing connection, and `pip` cannot fetch one
package. Sections 3 and 6 can be built and tested before that, but not used on staging.

## 1. The problem

1. **Sleep under a connection. Confirmed.** `splice` moves only the gateway's own clock (`:804`,
   `:827`). `driver.touch` runs only when a request is routed (`sandboxes.rs:956`). The driver stops
   the pod when `now - touched > idle` (`kube/mod.rs:2132`), 15 minutes. The same holds for a
   streaming answer. The visitor sees a cut connection without a close frame.
2. **No always-on.** `node22.rs:201-209` refuses `min_instances` above 0, because a retired instance
   that never sleeps would live until some stop reaches it. The plan and the schema allow the field.
3. **Non-browser clients.** `websocket_origin_ok` (`proxy.rs:444`) refuses a missing `Origin` for an
   anonymous visitor.
4. **No way to tell clients apart.** An app never gets a client address. An app with its own sign-in
   can only have one common limit, so one bad client locks out everybody.
5. **Python** is in the schema and refused at `manifest.rs:95`. The builder, its admission rule and
   the health probe are made for `node:22-alpine`.

## 2. Activity of open connections

### Options

| Option | Cost | Verdict |
|---|---|---|
| A. The gateway calls `/upstream` again while a connection is open | S | No. That route wakes and starts instances. A closing connection could start an app. |
| B. The gateway reports activity on a new internal route | S to M | **Chosen.** One batch a minute, touch only. |
| C. The supervisor in the sandbox reports open sockets | M | No. The app could influence the report, and it cannot tell a visitor from an outgoing connection. |
| D. Keep the app awake while any connection is open | S | No. One forgotten browser tab keeps it awake for ever. |
| E. The gateway keeps the socket while the app sleeps | L | Later, if ever. The app needs a special protocol to get its state back. |

### What counts as activity

| Traffic | Counts |
|---|---|
| WebSocket text, binary and continuation frames, both directions | yes |
| WebSocket ping, pong, close | no |
| Bytes of a request body or an answer body | yes |
| In `text/event-stream`: chunks that hold only comment lines (start with `:`) and empty lines | no |

`FrameTracker` already follows the frame borders. It also gets the opcode, and a second tracker
follows the visitor's direction (masked frames). The rule "bytes keep the *gateway's* socket open"
(`RUUM_GATEWAY_WS_IDLE`, 10 minutes) does not change.

### Behaviour

1. The gateway keeps one entry per deployment with an open connection: the time of the last data.
2. Every **60 s** it sends the entries that changed since the last report:
   `POST /internal/gateway/v1/activity`, at most 500 items per call, with the gateway's credential.
   An item holds tenant, app, deployment, environment and the **age** of the last data in seconds
   (never a clock time, so clock differences do not matter).
3. For each item the core reads its own record, as `/upstream` does. The deployment must serve and
   its slot must name a running instance. Then it calls `touch` and `mark_active` (this fixes F-3).
   In every other case it does nothing. **It never wakes and never starts.**
   - The report can reach any server replica, also one that never saw this app. So the core reads the
     **shared slot** in the database, not only the map of the process, checks the identity in the driver's
     status, and puts the instance into its map. Then the sweeps of this replica see it too.
   - `serving` is not enough here: it does not look at the trash (`get_app` also returns a trashed app,
     `store/postgres.rs:1247`), and `deployment_info` has the same gap (`ruum-api/src/internal.rs:304`). The
     route also asks `app_in_trash` (`internal.rs:431`), which exists.
4. An item older than 5 minutes is ignored.

| State or failure | Result |
|---|---|
| Data flows | The app stays awake. The idle time is at most about 1 minute longer than today (up to 5 minutes after a core failure). |
| Only heartbeats | The app sleeps after 15 minutes. The visitor gets `1001`, not a bare cut (see "Close codes"). |
| The core does not answer | The gateway keeps the entries and tries at the next tick. The app sleeps only after about 14 minutes of failures. |
| A gateway replica stops | Its sockets close. Clients connect again through the other one. |
| A publish or rollback | The sockets close with `1012` (service restart), not `1008`, spread over 5 s. A lost right stays `1008`, at once. |

**Close codes.** The gateway sees only that the app's side ended. It cannot tell sleep, crash and daily
replacement apart. So there is one code for all of them:

| What the gateway sees | Code |
|---|---|
| The app's side ended without a close frame of its own, between two frames | `1001` |
| The app sent its own close frame | that frame, nothing added |
| The app's side ended inside a frame | a bare cut, as today |
| The host serves another deployment | `1012` |
| The right is gone, or the core cannot answer (fail closed, as today) | `1008` |

`still_allowed` answers only yes or no today (`ruum-gateway/src/lib.rs:888`). It must say which case it is.

**SSE needs a line reader.** A chunk can end in the middle of a line, so the rule needs a small state per
answer. With a `Content-Encoding` the gateway cannot read the lines: then every byte counts as data.

**Honest limits.** Heartbeats made by the app itself (for example Socket.IO sends them as text) look
like data and keep the app awake. A client that connects again after each close also wakes it each
time. Ruum cannot tell either from use. The workspace limit and the usage meters bound the cost. An
app whose clients stay connected all day should be always-on.

**Cost.** One report per gateway replica and minute. One record read, one instance status and at most
one record write per active app and report. Measure with 256 active apps on the build server.

### Recheck of long answers (F-2)

An answer that is still open after 5 s gets the recheck of a WebSocket: every second, through the
cache of at most 3 s, with the same visitor rule. When the right is gone, the gateway cuts the body.
This applies to apps only, not to static files (changed on 2026-12-30, card HUNT-FIX: also to static files
over 64 KiB, and to one that begins late; STEP3, "Open connections and a removed right"). It sits on the open request slot of card GW-2 (`s3/gw-2`), so it comes after that card.

Two differences from a WebSocket:

- **A release does not cut an answer.** An HTTP client does not connect again by itself, and design 9.11 says
  that HTTP requests drain. The answer goes on, with the right checked against the new deployment, until the
  old instance stops (at most about 70 s, section 3).
- **A core failure.** WebSockets fail closed on the first failed recheck. For downloads this would turn one
  short core failure into a cut of every open download. See section 13, open point 1.

## 3. Always-on

### Options

| Option | Cost | Verdict |
|---|---|---|
| A. `idle_timeout: None` and good stops | M | No. Each missed stop is an instance that runs for ever and costs money. A deleted deployment takes its slot row with it (`on delete cascade`, migration 0023), so then no row even names the instance. |
| B. A Kubernetes Deployment per app | L | No. It goes around the seal, the launch ledger and the slot. |
| C. **Keep the idle timer; a keeper touches the instance while its deployment is live** | M | **Chosen.** |

Why C: the safe state is "it ends". If every sweep fails, a retired instance still ends after
15 minutes. If the keeper fails, an always-on app goes to sleep and wakes at the next request. The
driver, its record and its seal do not change.

### The keeper

It runs every **30 s** in every server replica, with a random offset and **no lock**. A touch can be repeated
without harm, and the shared slot already allows one start only. (A session lock would hold a pool
connection for a whole round, the fault of M-240.) It reads the live deployments with `min_instances: 1`
(a narrow system lookup, with a partial index). Each process starts at most 5 instances at a time, so a
lost node does not become a storm.

**What may run** is decided in this lookup, not by `serving`: the app is not in the trash, the space is
not over a cap, the plan still allows always-on, and the app is among the first N always-on apps of its
workspace (oldest first). So a restore from the trash, a rollback to an always-on version or a smaller
plan cannot go around the limit that the publish checks.

| It finds | It does |
|---|---|
| Running and healthy | `touch` and `mark_active`, at most every 3 minutes (a touch writes the whole record to Kubernetes) |
| No instance, stopped, or scaled to zero | Starts it through the directory's flight. The shared slot still allows one start only. |
| Ended by itself | Starts it again with the backoff of RUNTIME-2 (at once, 10 s, 30 s, 2 min, then 5 min) |
| Ended by the platform (node drain, lost pod) | Starts it again at once |
| Running but unhealthy for 5 minutes, as this process saw it | Stops this instance ID and starts it again, with the same backoff |
| Workspace limit full | Tries again at the next round. The app's status says why. |
| App suspended, in the trash, or over a usage cap | Nothing. The instance ends. |
| The store or the runtime cannot be read | Nothing in this round |

- **Previews are never always-on.** `min_instances` is ignored there and the stage says so.
- **One instance only.** `min_instances` above 1 gives `409 runtime_not_ready` with the pointer.
  `max_instances` above 1 stays accepted: it is an upper limit, the plans allow 2 and 5
  (`apps/plan.rs`), and one instance keeps it. A refusal would break the next deploy of apps that work
  today. The stage says "Ruum runs one instance for now" (this answers that part of I613-16).
- **Places.** An always-on app always takes one of the workspace's places (4 by default). The count of LIM-1
  must hold this place **also while the instance is down**. Today a stopped instance frees its place, so a
  preview could take it during a crash or the daily replacement, and the bot would stay down.
  An app counts once, also when its old and new version overlap.
- **Limit.** At most **1** always-on app per workspace. A publish counts under the workspace lock of LIM-1, in
  the release transaction, so two publishes at the same time cannot both pass. The second gets
  `403 plan_limit_reached`.
- `workers:` of design 9.11 is not built here. The keeper is the part that it will use.

### A release

1. The release commits. The gateway sends new requests to the new deployment.
2. The directory gets a hint `released(old, new)` in the same process. It starts the new instance if the
   app is always-on or the old instance runs. An app that sleeps stays asleep.
3. The old instance stops when the new one is healthy, or after **60 s**. It gets `SIGTERM` and the
   driver's 10 s. At a full workspace it stops first, and the new one takes its place.
4. If the process dies between these steps, the keeper starts the new one within 30 s (always-on), or the
   next request does. The sweep below stops the old one.

**Two traps:**

- **Today's sweep would break step 3.** It stops an instance as soon as its deployment does not serve, 0 to
  30 s after the release. It must wait until 60 s after the release, for a deployment that a release
  replaced. The release time is the `published_at` of the deployment that is live now (migration 0011), so
  this needs no new column. An automatic rollback still stops the broken instance at once.
- **The new version takes the database password away from the old one.** A binding that both versions have
  keeps its row (`bindings.rs:1553-1561`), so both use one database role, and the start of the new version sets
  a new password. From then on the old version keeps its open database connections but cannot open new
  ones. This happens today too. Its sockets get `1012` in the first 5 s, so little work is left. The app
  guide must say it. A role with two valid passwords is not possible in Postgres.

For up to about 70 s two versions can run. The app guide must say so: a bot that may exist only once
needs a lock in its database.

### Retired instances (I613-12)

| Line | What | Within |
|---|---|---|
| 1 | The release hint above, for **every** sandbox app, not only always-on | about 70 s |
| 2 | The sweep also reads slots from the database that name an instance and whose deployment no longer serves (100 per round), so an instance whose server process is gone is found. It clears the slot after a good stop, and it moves on from the last key it read: 100 slots whose stop always fails must not block the rest. Same tenant and identity checks. A store error decides nothing. | 60 to 120 s |
| 3 | The idle timer. The keeper and the activity report touch only a deployment that serves. | 15 min |

### Replacement before the password ends (F-1, closes D5-1 and B1D-D3)

| Option | Verdict |
|---|---|
| A runtime API call for a fresh password | No. Every app must change its code, and most pools cannot do it. |
| Start the new instance before the old one stops | No. `issue_credentials` sets a new password on the same role, so the old instance could not open new connections. It also needs two instances in one slot. |
| **Stop, then start** | **Chosen.** The gateway holds requests while it starts (at most 10 s, then its `503` page with `Retry-After`). |

- The age of an instance is the time in its ID (UUIDv7, chosen by the slot claim). No migration.
- **Wake:** if the ID is older than **20 h** and the app has a database binding, the directory stops
  the instance and starts a new one, instead of a wake. A wake costs a start anyway. Two places wake:
  `run` (`Action::Wake`) and `use_instance` (`sandboxes.rs:1050` and `:1179`). Both need the rule.
- **Running:** replaced at a fixed age between **20 h and 23 h**, taken from a hash of the instance ID, so that
  apps that started together after a node upgrade do not all restart together. Sockets close with `1001`.
- **No "quiet moment".** The first version waited for a moment without open connections. Nobody
  knows that moment: the gateway reports data, not the absence of connections, and a silent gateway
  looks the same as a quiet app. An app that is quiet for 15 minutes sleeps, and then the wake rule replaces it.
- **Who does it:** the sweep, for instances in its map. After a server restart, a routed request, an
  activity report or the keeper puts the instance into the map again.
- `stop` returns when Kubernetes accepted the deletion, not when the pod is gone. So the old process can
  still run for its 10 s while the new one starts. "Stop, then start" does not mean "never two".
- Apps without a database are not replaced. They have no password that ends.
- Failure: the old instance stopped and the new one does not start. The keeper or the next request tries again.

## 4. WebSockets for clients that are not browsers (P-86)

**Why the rule exists.** A browser sends cookies with a WebSocket handshake from any site. So a hostile
page could open a socket as the visitor. Browsers always send `Origin` in a handshake (RFC 6455), so
the gateway compares it.

| Option | Verdict |
|---|---|
| A manifest switch per app or path | No. It suggests a protection that does not exist: any program can send the right `Origin` today, also the first service's plug-in. |
| Allow each missing `Origin` | Almost. A company proxy that removes `Origin` would open the hole again for cookies. |
| **Allow a missing `Origin` only when the request has no `Cookie` header** | **Chosen.** Without a cookie there is nothing to hijack. |

| Handshake on a public app | Result |
|---|---|
| Own `Origin` | passes, as today |
| Another `Origin`, `null`, or two | `403`, as today |
| No `Origin`, no `Cookie` | **passes as anonymous**, with the app's `public_role` or no role |
| No `Origin`, with any `Cookie` | `403` |

Private apps do not change: without a credential the check ends before this rule. The app's own
`Authorization` value reaches the app as today (the platform secrets are refused by card GW-2). The
app must check it, so the guide says: "`Ruum-User` with `actor: anonymous` is not a sign-in".
Shares per app and tenant stay. This changes a test that holds today's rule
(`crates/ruum-gateway/tests/sandbox_proxy.rs:733-746`) and the unit test in `proxy.rs`: the card names
the decision, so it is not a silent edit.

## 5. A client pseudonym for app rate limits

### Options

| Option | Privacy | Verdict |
|---|---|---|
| Pass the address | bad, against design 9.6 | No |
| Rate rules in the manifest, applied by the gateway | best: the app learns nothing | Good for later. It cannot count *failed* sign-ins or messages in a socket. |
| **A keyed pseudonym in a header, on request** | medium | **Chosen** |
| The same for every app, always | worse: apps get it that never need it | No |

### Behaviour

- Manifest: `client_id: daily`. Default: none. The publish approval shows: "This app can recognise
  visitors who are not signed in, for one day."
- Header: `Ruum-Client: c1_<22 characters>`, 128 bits, base64url.
- Value: a keyed BLAKE3 hash over a fixed text, tenant, app (for a preview also the deployment), the day, and the
  IPv4 address or the IPv6 `/64`. The key is derived from the gateway's token key in a **domain of its
  own**, so it never equals the buckets of REPORT-LIM.
- The day changes at a time of day that depends on the app, so not all limits start again at once.
- Only for `actor: anonymous`. Signed-in people, agents, partners and apps have `sub`.
- The address comes from the function that REPORT-LIM uses (`reports/address.rs`). If the gateway does
  not know it (`Source::ProxyItself`), **it sends no header** and logs a warning without the address.
  The app then uses its common limit.
- `ruum-*` headers of the client are already removed, so nobody can send their own value.
- WebSockets: the value of the handshake.
- On a laptop without a proxy in front, the address is always `ProxyItself`, so an app never sees the header
  there. The guide must say so, and the app must work without it.
- Telemetry: the field names `ruum-client` and `ruum_client` go on the deny list, and the scrubber
  replaces `c1_` followed by 22 characters in log text.

**What stays possible, said plainly.** For one day an app can see that two anonymous visits, or an
anonymous visit and a signed-in one from the same connection, come from the same address. A person who
visits from an address learns the value of that address in that app, and so can test whether another
visit came from there. People behind one company or mobile address share a value, so the guide says:
slow down, do not lock out. The other way round, a network with an IPv6 `/48` has 65,536 values (REPORT-LIM
counts the `/48` too for this reason), so an app always needs its common limit as well. For Ruum this is still personal data: the privacy notice must name it.

## 6. Python

### 6.1 Base image

| Option | For | Against | Verdict |
|---|---|---|---|
| `python:3.13-alpine` | as node22; has `wget` for the probe | musl: packages without a musl wheel need a compiler | No |
| **`python:3.13-slim` (Debian, glibc)** | nearly every package with compiled code has a wheel for it | larger; no `wget` | **Chosen** |
| Own image | small | we carry the updates | No |

Pinned by index digest and mirrored as `ruum-base/python3.13`, as `ruum-base/node22`. The supervisor is
static, so it runs on both. Python 3.13 gets **security fixes only** since autumn 2026, until about
October 2029 (PEP 719), see question 4.

### 6.2 Dependencies and the lock file

| Option | Verdict |
|---|---|
| `requirements.txt` without hashes | No. Two builds of one archive can differ. |
| **`requirements.txt` with exact versions and hashes** | **Chosen.** `uv`, `pip-tools` and Poetry can write it. `pip` is in the base image. |
| `uv.lock` | Later. Needs a new binary (the owner's approval) and a second format. |
| `pylock.toml` (PEP 751) | Later. `pip` still calls its support experimental. |

The builder checks the file itself before a pod starts. Each entry is `name[extras]==version`, an
optional marker, and at least one `sha256`. It refuses every option line, URL, path, `-e`, `-r` and
`--index-url`. The error names the line and gives the command:
`uv pip compile --universal --python-version 3.13 --generate-hashes requirements.in -o requirements.txt`.
(Without `--universal`, a file made on a Mac lacks the packages that only Linux needs.) No file means no
dependencies. **`pip` never reads the author's file.** The builder writes a new one from its own parsed entries,
so a line that the two parsers understand differently cannot pass the check.

The fixed steps in the build pod:

```text
rm -rf /work/app/.ruum/site
python3 -I -m pip --isolated install --require-hashes --only-binary :all: --no-cache-dir
        --index-url https://pypi.org/simple
        --target /work/app/.ruum/site -r <the file that the builder wrote, outside /work/app>
<the app's build command, if any>
python3 -I -m compileall -q --invalidation-mode unchecked-hash /work/app
```

- `-I`: a file `pip.py` or `json.py` in the app cannot replace a module of the installer.
- `--isolated`: `pip` ignores `PIP_*` variables and the user's `pip.conf`. `-I` does not do that: it stops
  only `PYTHON*` variables and the user's packages.
- `compileall` ends with an error if **one** file does not compile, and some good packages ship such files
  (templates, tests for other versions). So its exit code must not fail the build. The build log gets the count.
- `--only-binary :all:`: **no package code runs during the install.** This is stricter than node22,
  where install scripts run. A package without a wheel fails with its name and "this package has no
  ready-made wheel for Python 3.13 on Linux". No compiler is in the image.
- `--target`, not a virtual environment: the output reader drops absolute links
  (`ruum-runtime/README.md`, "The output"), and a virtual environment has one to its interpreter.
- `unchecked-hash`: the image layer sets every file time to 0. Normal `.pyc` files compare file times,
  so Python would compile everything again at **each** cold start and could not save it (read-only root).
- Allow list of the proxy: `pypi.org` and `files.pythonhosted.org`. The npm host is not on it. Needs S-86.

**Size.** The output cap on Kubernetes is 64 MiB (`KUBE_OUTPUT_MAX`), because the server holds the
output in memory. Large data packages will not fit. Version 1 fails with the size in the message. Raise
the cap only after the relay (6.4) can stream. Measure first.

### 6.3 Running: supervisor and health

- Command: `/bin/sh -c <start>`, as node22, in `/app`, user 10001, one process by default.
- Extra image environment: `PYTHONPATH=/app/.ruum/site`, `PATH` with `/app/.ruum/site/bin` first,
  `PYTHONUNBUFFERED=1` (output goes to a pipe; without it the last lines before a crash are lost),
  `PYTHONDONTWRITEBYTECODE=1`, `PYTHONFAULTHANDLER=1`, `HOME=/tmp`.
- The supervisor sends `SIGTERM` to its one child only (`run.rs:491`). If that child is a shell that
  waits, Python never gets it. A test under runsc must show that `python app.py` gets the signal. If not, the guide says `exec`.
- **Health.** Today's probe is `wget` from the image (`config.rs:140`), which slim does not have. New:
  `ruum-supervisor probe <url>`, for both runtimes, with the static binary that is already mounted.
  It uses no file and no variable of the app. It still runs inside the sandbox (decision 0006 G point 1).
- **The most common mistake.** `uvicorn` listens on `127.0.0.1` by default. The probe would pass and
  the gateway could not connect, so visitors would see "starting" for ever. So the probe also connects
  to the pod's own address, which it reads from the network interfaces (no new variable in the pod). The stage error says: "The app listens on 127.0.0.1 only. Start it with `--host 0.0.0.0`."
- Outgoing HTTPS goes through `HTTPS_PROXY`. `requests` and `httpx` read it. `aiohttp` needs `trust_env=True`. The guide says so.
- The new probe changes the expected pod, so it must come **after RUNTIME-1**.

### 6.4 Builds without a network path to the core

**Today.** A node22 build pod runs install scripts and can reach port 8092 of `ruum-server`
(`builder-rbac.yaml`, `builds-only-to-egress-and-channel`). The listener has TLS, a one-use token, an
address check and caps. Still, untrusted code speaks to the process that holds the platform's keys.

| Option | Cost | Verdict |
|---|---|---|
| Same channel for Python | 0 | Not worse than node22, but the path stays |
| Object storage with signed links | M | No. Builds could reach any bucket at that provider, and the laptop uses another store. |
| Source as an image layer, output through the pod log | M | No. Large output would go through node disks and the log API. |
| **A build relay** | M | **Chosen** |

`ruum-build-relay` is one small process with no database, no Kubernetes rights, no registry
credential and no platform key. The core puts a source there and takes the output from there. Build
pods reach only the relay and the egress proxy. Network policies refuse every other path, and the
relay cannot open a connection to the core.

- Two listeners: one for build pods (the two present routes and their checks), one for the core with its own credential.
- It holds a source or an output on its own size-limited disk, at most 10 minutes. It gives a source out once. It
  deletes an output when the core **confirms** it, not when the core reads it: a cut transfer must not lose a build.
- **Exactly one replica.** Today a pod speaks to the server replica that started its build
  (`server.yaml:262`), and that replica knows the token and the pod's address. The relay has no shared state,
  so two replicas would lose half of the builds. A restart of the relay fails the builds of that moment.
- The core sends the build ID, the hash of the token, the cap, and later the pod's address (known only after the
  pod exists). Until the address is there, the relay answers "not yet".
- **It needs its own TLS key.** Today's channel uses the identity derived from the record key. That key must
  never reach the relay.
- A broken relay fails builds as "try again". Running apps do not notice.
- What is left: a break-in into the relay could change the output of other builds that run at that
  moment. Before, it would have been a break-in into the core.

**Order:** the relay does not block Python. A Python build runs less foreign code than a node22 build (wheels
only), over the same path that node22 uses today. The relay improves both and is a track of its own. If the
panel wants it first, it should also say why node22 may stay on.

### 6.5 Code structure and SDK

`node22` is a name in about ten places (`node22.rs`, both builders, `memory.rs:236`, `manifest.rs`,
the admission rule). First make a `ServerRuntime` table (name, base image, build steps, environment,
allowed hosts) and move node22 into it with no change of behaviour. `Node22Settings` becomes the
settings of all server runtimes. The rebuild of lost images (`s3/app-heal`) must use the same table.

A Python SDK (`ruum_app`): the check of `Ruum-User` with the test vectors in
`sdk/node/testdata/user-tokens.json`, plus ASGI and WSGI middleware. Python has no Ed25519 in its
standard library, so it needs the `cryptography` package. It is vendored until a person publishes it (as E-4).

## 7. Threat model

| Attacker and goal | Defence | What is left |
|---|---|---|
| A visitor keeps an app awake to cost its owner money | heartbeats do not count; socket shares; workspace limit; meters | data every few minutes does it, as a normal request does today |
| A free app keeps itself awake through its own client | the same limits | possible today with a request every 14 minutes; not worse |
| A stolen gateway credential reports false activity | touch only; the core's record decides; no start, no new data | running apps stay awake |
| An old version goes on working after a rollback | three lines (section 3); its live run token ends, because it no longer serves | up to about 70 s; about 2 min when the server process died; at worst 15 min |
| An app crashes on purpose to load the platform | backoff up to 5 min; one start per slot | one start per 5 min |
| A hostile page opens a socket as the visitor | `Origin` rule; a missing `Origin` never with a cookie | none known |
| Programs open many anonymous sockets | shares per app, tenant and gateway | one client can fill one app's share. The app can use `Ruum-Client`; a gateway share per address is a follow-up. |
| An app wants to follow people across apps or for weeks | key per app and day; only anonymous; only on request | within one app, one day (section 5) |
| A changed package on PyPI | hashes, exact versions, fixed index | the author locks a bad version; the app then harms its own data only |
| Package code attacks during a build | wheels only; gVisor; no secrets; relay | the app's own `build` command runs code |
| Install tool tricked by files in the archive | `-I`, own parser, no `pip` settings from the archive | faults in `pip` itself, inside the sandbox |

## 8. Contract changes (all additive)

`CLAUDE.md` allows contract changes only in a contract change, never as a side effect of a feature. So all
rows below go into one card, LR-0, before the feature cards.

| Contract | Change |
|---|---|
| `contracts/manifests/app.schema.json` | `client_id: { enum: [none, daily] }`; the texts of `min_instances` (one instance, live only, restart about once a day with a database), `max_instances` (one instance for now) and `python3.13` (lock file, wheels only) |
| `gateway.openapi.yaml` | the WebSocket rule of section 4 (P-86 asks for it), the close codes `1001`, `1008`, `1012`, the header `Ruum-Client` |
| `openapi.yaml` | status reasons `always_on_waiting` and `always_on_backoff` of an app; the limit in `403 plan_limit_reached` |
| Internal, not public | `POST /internal/gateway/v1/activity`. During a rollout the gateway takes `404` as "not there yet". |
| Migrations | a partial index for live deployments with `min_instances`; a partial index for slots that name an instance; none for the ages or the release time |
| Design text | 9.5 (always-on), 9.6 (the daily pseudonym), 9.11 (what of `workers` this covers) |

## 9. Provisional limits

| Limit | Value | Source |
|---|---|---|
| Activity report | 60 s, 500 items | a fifteenth of the idle time |
| Recheck of long answers | from 5 s, then every 1 s | the WebSocket rule |
| Keeper round | 30 s, a touch every 3 min, 5 starts at a time | the present sweep; a fifth of the idle time |
| Stop of the old version | 60 s + 10 s | a guess; measure a Python start |
| Replacement (database only) | wake from 20 h, running at 20 to 23 h by hash | the 24 h password |
| Always-on apps per workspace | 1, Team plan | staging holds about 10 instances of 256 MB |
| Relay storage | 10 min, output cap 64 MiB | today's cap |

## 10. Cards

Order: LR-0, RUNTIME-1 and RUNTIME-2, then LR-1, LR-2 and LR-4 **one after the other** (all three change
`sandboxes.rs`), then LR-3, LR-5a and LR-5b. LR-6 and LR-7 need only LR-0 and, like LR-2 and LR-3, change `proxy.rs`: one
at a time. The Python line is LR-8, LR-9, LR-11a, LR-11b and LR-12, the relay is LR-10a and LR-10b; both can run beside it. The runs 40 to 42
change `sandboxes.rs`, `proxy.rs` and the
builder too: start after they are on main.

```markdown
ID:          LR-0
Goal:        The contract and design text of section 8, in one contract change.
May change:  contracts/ (the files of section 8), docs/DESIGN.md 9.5, 9.6, 9.11, a decision record.
Done when:   the contract checks pass; old manifests stay valid; P-86 is answered in the text.
After:       questions 1 to 4
Effort:      S
```

```markdown
ID:          LR-1
Goal:        No sandbox runs with an expired database password (F-1; closes D5-1, B1D-D3, B-1e).
May change:  crates/ruum-core/src/apps/sandboxes.rs, the text in bindings/database.rs.
Done when:   an instance older than 20 h with a database binding is replaced instead of woken, and
             the spec maker runs again, on both wake paths; a younger one is woken; a running one is
             replaced at its age between 20 h and 23 h; one without a database never; two replicas
             make one replacement; a Postgres test logs in with the password after a wake at a shifted
             time; a mutation per wake path that always wakes fails.
After:       RUNTIME-2 (the same state machine), s3/app-heal
Effort:      M
```

```markdown
ID:          LR-2
Goal:        An app stays awake while data flows on a WebSocket or a stream (item 1, F-3).
May change:  crates/ruum-gateway/src/{proxy,lib,main}.rs and a new activity.rs,
             crates/ruum-api/src/internal.rs, crates/ruum-core/src/apps/sandboxes.rs, app_sign_in wire types.
Done when:   first a test that fails today: idle time 2 s, one WebSocket with a text frame each
             second and no other request, open after 6 s; the same for a streaming answer; with
             pings only, and with SSE comments only (also split over chunks), the app sleeps; a
             report that reaches a replica that never saw the app works; a report for a sleeping,
             retired, trashed, foreign or unknown deployment starts and touches nothing; the slot counts for the workspace limit all the time; no credential, 401; a core
             that fails for one report loses nothing; load with 256 active apps measured.
             Mutations: count pings; let a report start an app.
After:       s3/gw-2, LR-1 (the same file)
Effort:      M
```

```markdown
ID:          LR-3
Goal:        A removed right ends a long answer; the close codes of section 2 (F-2).
May change:  crates/ruum-gateway/src/{proxy,lib}.rs.
Done when:   a stream of a person whose role is removed ends within 5 s and another person's goes on;
             a short answer costs no recheck; a download goes on over a publish until the old
             instance stops; after a publish sockets get 1012 within 5 s, after a lost right 1008,
             after a sleep 1001; an app's own close frame is not followed by a second one; the
             recheck load at the open request cap is measured.
After:       LR-0, LR-2, open point 1 of section 13
Effort:      M
```

```markdown
ID:          LR-4
Goal:        A retired instance stops at once, whoever started it (I613-12).
May change:  crates/ruum-core/src/apps/{sandboxes.rs,deployments.rs,store/}, one migration (index).
Done when:   after a publish and after a rollback the old instance stops within 70 s, and not before the
             new one is healthy or 60 s passed; with the starting process gone, another replica stops
             it within 120 s; 100 slots whose stop fails do not block the next one; an instance of a deployment
             that serves, of a start check or of another tenant is never stopped; a store error stops
             nothing; the new query uses an index (plan test).
After:       LR-1, LR-2 (the same file)
Effort:      M
```

```markdown
ID:          LR-5a
Goal:        The keeper, behind a server setting that is off (item 2).
May change:  crates/ruum-core/src/apps/{keeper.rs,sandboxes.rs,store/}, the server wiring, one migration (index).
Done when:   an always-on app without visitors runs after three idle times; it starts after a publish,
             a pod loss and a server restart without a request; two replicas make one instance;
             with the keeper off the instance sleeps after its idle time, and a mutation that removes the
             idle timer fails; trashed and capped apps and a second always-on app are not touched,
             also after a restore, a rollback and a smaller plan; at most 5 starts at a time.
After:       RUNTIME-1, RUNTIME-2, LR-1, LR-4
Effort:      M
```

```markdown
ID:          LR-5b
Goal:        Always-on for authors: the manifest, the limit, the kept place and the status.
May change:  crates/ruum-core/src/apps/{limits.rs,deployments/node22.rs,manifest.rs,store/,mod.rs}.
Done when:   min_instances 1 is accepted on the Team plan and 2 is refused; max_instances 2 still deploys;
             previews sleep; of two publishes at the same time one gets 403; a preview cannot take the
             place of an always-on app that is down; publish works in a full workspace; the status
             gives the reason; a staging check drains a node. Then the setting of LR-5a goes on.
After:       LR-0, LR-5a, question 1; for bots with outgoing connections: S-86 and I6-17
Effort:      M
```

```markdown
ID:          LR-6
Goal:        Non-browser WebSockets on public apps (item 3, P-86).
May change:  crates/ruum-gateway/src/proxy.rs and its tests.
Done when:   the four rows of section 4 hold on the apps domain and a custom domain; a private app
             still refuses; Ruum-User says anonymous; mutations "ignore the cookie" and "allow a
             foreign Origin" fail. The changed tests name this decision.
After:       LR-0 (the panel's answer to P-86)
Effort:      S
```

```markdown
ID:          LR-7
Goal:        The daily client pseudonym (item 4).
May change:  crates/ruum-gateway/src/{proxy,token}.rs, reports/address.rs (move to a shared module),
             the manifest, the publish approval, the telemetry deny list, the privacy notice text.
Done when:   the same address gives the same value on two gateway replicas on one day, another one on
             the next day, in another app and in a preview; two addresses of one /64 are equal;
             signed-in people, agents, partners and apps without the setting get no header; a client's own
             Ruum-Client never passes; an unknown address gives no header; the value does not
             survive in stored logs; the report buckets do not change. A privacy review is done.
After:       LR-0, question 2
Effort:      S to M
```

```markdown
ID:          LR-8
Goal:        One table of server runtimes; node22 moves into it with no change of behaviour.
May change:  crates/ruum-core/src/apps/deployments/, crates/ruum-core/src/runtime/,
             crates/ruum-runtime/src/builder/, image_heal.rs, the server wiring.
Done when:   the node22 suites pass unchanged; an unknown runtime is refused in one place.
After:       s3/app-heal
Effort:      M
```

```markdown
ID:          LR-9
Goal:        The health probe of the supervisor, for every runtime.
May change:  crates/ruum-runtime/supervisor/, crates/ruum-runtime/src/{config,driver}.rs, src/kube/pod.rs.
Done when:   `ruum-supervisor probe` passes on 2xx and 3xx only, has a time limit and ignores the app's
             environment; an app on 127.0.0.1 only fails with the clear message; it works in an image
             without wget; sandboxes of the previous release keep their token renewal.
After:       RUNTIME-1, s3/sbx-2
Effort:      S to M
```

```markdown
ID:          LR-10a
Goal:        The build relay as a program, with its protocol and tests. Nothing uses it yet.
May change:  a new crate crates/ruum-build-relay, deploy/images/, images.yml.
Done when:   wrong token, wrong address, an address that is not known yet, a second source read and an
             output over the cap are refused; an output stays until the core confirms it; a full disk
             refuses new builds and keeps the running ones; nothing is on the disk after 10 minutes.
After:       none
Effort:      M
```

```markdown
ID:          LR-10b
Goal:        Builds go through the relay: build pods have no network path to the core.
May change:  crates/ruum-runtime/src/builder/kube.rs, crates/ruum-server (the channel goes away one release
             later), the staging charts, netpol-probe.sh, build-check.sh.
Done when:   node22 builds pass through it; from a build pod every port of ruum-server is refused (a live
             probe row); the relay holds no key of the platform and cannot reach the core; a relay
             restart fails a build as "try again"; the old channel still works during the rollout.
After:       LR-8, LR-10a
Effort:      M
```

```markdown
ID:          LR-11a (R-4)
Goal:        The python3.13 builder. The manifest still refuses the runtime.
May change:  crates/ruum-runtime/src/builder/, the base image mirror, builds-admission.yaml, test apps.
Done when:   a missing hash, an option line, a URL and a package without a wheel fail with their
             messages; pip gets only the file that the builder wrote; hostile fixtures (a pip.py, a
             pip.conf, a .ruum/site in the archive, a build command that tries the forbidden
             addresses) reach nothing; a package with one file that does not compile still builds; no
             .pyc is made at the start; image size and build memory are measured.
After:       LR-8
Effort:      M
```

```markdown
ID:          LR-11b (R-4)
Goal:        python3.13 runs, and the switch goes on.
May change:  crates/ruum-core/src/apps/manifest.rs, the runtime table of LR-8, status and smoke checks.
Done when:   a FastAPI app with a WebSocket and a WSGI app pass the deployment cases on the build
             server under runsc; SIGTERM reaches the app; the last line before a crash is in the
             log; cold start and memory are measured and compared with 3 s (decision 25). One
             staging build with a dependency and one visit pass before the switch goes on.
After:       LR-0, LR-9, LR-11a; on staging: S-86 and I6-17
Effort:      M. Demand: the first service's server (Python 3.12 today; not tested on 3.13).
```

```markdown
ID:          LR-12
Goal:        The Python SDK and the app guide for long connections and Python.
May change:  sdk/python/ (new), gallery/ (one template, the app.yaml reference).
Done when:   it passes every shared token vector, good and bad; ASGI and WSGI middleware refuse a
             missing token; the guide covers 0.0.0.0, the proxy, reconnect with a random wait after
             1001 and 1012, the daily restart, two versions during a release, and Ruum-Client.
After:       LR-11b
Effort:      M
```

## 11. Questions for the owner

1. **How many apps of a workspace may run all the time?** An always-on app takes a place and costs
   money also when nobody uses it.
   *Recommended: Team plan only, one app per workspace at first.* Raise it when real costs are known.
2. **May an app recognise a visitor who is not signed in, for one day?** It needs this to stop one bad
   client without locking out everybody. It never sees the address.
   *Recommended: yes, but only for an app that asks, shown to you when it is published, and named in the
   privacy notice.*
3. **May Ruum restart a busy app that has a database about once a day?** Visitors wait a few seconds,
   open connections reconnect, and a running download breaks. Without this the app loses its database.
   *Recommended: yes. Apps without a database are not restarted.*
4. **Start with Python 3.13?** It now gets security fixes only, until about 2029. 3.14 is newer, but
   some packages may not support it yet.
   *Recommended: yes, 3.13 first, as you decided. Add 3.14 as a second choice later.*

P-86 (section 4) needs only the panel's confirmation.

## 12. What I did not read or check

- Nothing was run: no failing test for item 1, no login with an expired password, no build.
- `kube/mod.rs`, `driver.rs`, `builder/kube.rs`, `node22.rs` and `deployments.rs`: only the parts named here.
- The open branches: file lists and parts of `s3/app-heal`, `s3/gw-2` and `s3/i-8`. Not the diffs of
  `s3/rt-sec`, `s3/sbx-2` and `s3/r-5`. Check section 3 against them before work starts.
- `STATUS.md`, `DESIGN.md`, `STEP2.md` and `STEP3.md`: only this area, mostly by search. The first service's code: not at all.
- Caddy: a config reload may cut WebSockets at the edge. I did not check it.
- Facts about Python packaging: the end dates of 3.13 and the state of `pylock.toml` come from web
  search results, not the full pages ([PEP 719](https://peps.python.org/pep-0719/),
  [PEP 751](https://peps.python.org/pep-0751/)). Wheel coverage, `uvicorn`'s default address, proxy
  support of the libraries and `.pyc` rules are from general knowledge: LR-11a and LR-11b must test them.
- The law behind section 5 needs someone qualified, like the other privacy questions.

## 13. Critic

Checked on 2026-12-22 against the code of `3ab39b5a`, by reading only. The choices in section 0 hold. F-1,
F-2 and F-3 are right: I followed each in code. The text above is already corrected.

### What I changed

| # | Severity | What was wrong | Now |
|---|---|---|---|
| 1 | High | **The old version loses its database at a release.** The design refused "start before stop" for the daily replacement because of the shared password, but used exactly that order for a release. A kept binding keeps its role (`bindings.rs:1553-1561`), so the new start resets the password. | Written down in section 3, with what is left for the old version. |
| 2 | High | **Today's sweep breaks the release plan.** It stops the old instance 0 to 30 s after a release (`sandboxes.rs:520-527`, `:573`), not "when the new one is healthy". | The sweep waits until 60 s after `published_at` of the new live deployment (LR-4). |
| 3 | High | **An always-on app could lose its place.** A stopped instance frees its LIM-1 place, so a preview can take it during a crash or a replacement. | The place is kept while the app is down (LR-5b). |
| 4 | High | **Egress was not named.** The server refuses egress control until S-86, so no bot and no `pip install` works on staging. | A precondition in section 0 and in the cards. |
| 5 | Medium | **"No open connection" cannot be known.** The report holds only entries with new data, so silence means nothing. | Removed. Replacement at a fixed age, spread by a hash. |
| 6 | Medium | **A trashed app counts as serving.** `serving` and `get_app` do not look at the trash, so the keeper would hold it up for ever. | The keeper and the activity route use a stricter rule. |
| 7 | Medium | **The limit of one always-on app had holes:** two publishes at once, restore, rollback, a smaller plan. | Counted under the workspace lock, and again by the keeper. |
| 8 | Medium | **`max_instances` above 1 was refused.** The plans allow 2 and 5, so apps that deploy today would fail. | Still accepted, with a note. |
| 9 | Medium | **The activity report could miss.** It can reach a replica whose map does not know the app. | The core reads the shared slot. |
| 10 | Medium | **Impossible close codes.** The gateway cannot tell a daily replacement from sleep or a crash. | One code, `1001`, when the app's side ends; `1012` only for a release. |
| 11 | Medium | **A release would cut every download** within about 3 s. Design 9.11 says that requests drain. | An answer goes on until the old instance stops. |
| 12 | Medium | **The sweep could get stuck** on the 100 oldest slots when their stop fails. | It moves on from the last key. |
| 13 | Medium | **Python builds:** `-I` does not stop `PIP_*` and `pip.conf`; `compileall` fails good builds; two parsers read one file; a lock file from a Mac lacks Linux packages. | `--isolated`, exit code ignored, the builder writes the file, `--universal`. |
| 14 | Medium | **The relay needs more than was said:** one replica, the pod's address after the start, its own TLS key, delete on confirm. | Added in 6.4. |
| 15 | Low | Contract edits were spread over feature cards, against `CLAUDE.md`. | One card, LR-0. |
| 16 | Low | LR-1 and LR-2 "in parallel" change the same file. | One after the other. |

**Needless parts removed:** the advisory lock of the keeper, the quiet moment, the 7-day restart of apps
without a database, and the relay as a condition for Python.

**Cards that were too big:** LR-5, LR-10 and LR-11 are now two cards each. LR-3 and LR-4 are now M.

### What stays open

1. **Core failure and long answers (a security choice, for the panel).** Failing closed at the first failed recheck
   turns a short core failure into a cut of every download and socket. *My proposal:* for HTTP answers, cut
   only after 15 s without an answer from the core; sockets stay as they are. The price: during a core
   failure a removed person can receive an answer that is already open for up to about 15 s more, over the
   5 s that STEP3 promises.
2. **The relay (LR-10a, LR-10b): is it worth two cards now?** It removes a real path from untrusted code to the core. But
   that path has TLS, a one-use token, an address check and caps, and I613-D1 chose it. I would do it after
   LR-1 to LR-5. This is a priority question, not a fault.
3. **Reconnect loops.** A client with only heartbeats that connects again after each `1001` wakes its app every
   15 minutes, for ever. The design accepts this. Count wakes per app in LR-2, so that the cost is known.
4. **"Two versions for 70 s" and bots.** A chat bot can answer twice during a release. The guide asks for a lock in
   the database. For always-on apps "stop first" may be the better default. Decide it with the first real bot.
5. **A lost node** (`runtime-verified.md`, RUNTIME-2, point 5): the pod stays `Terminating` and the record
   `Running`. The keeper then sees a running instance and only touches it. LR-5a depends on that part of the
   RUNTIME-2 fix, not only on the restart after a crash.
6. **Load.** Nothing is measured: the activity reports, the recheck of long answers, the keeper's writes.

### What I did not check

- Nothing was run. The open branches (`s3/gw-2`, `s3/app-heal`, `s3/sbx-2`, `s3/r-5`): only their card texts in `panel/`.
- The Docker driver, the supervisor (only the signal part), Caddy and the telemetry scrubber.
- How a space over its usage cap is recorded. I found the state `suspended` for the trash only, so LR-5a must first
  find out whether a usage cap stops apps at all today.
- `STATUS.md` and `STEP3.md`: only by search. `STEP2.md`: not at all.
- The `pip`, `uv` and `compileall` behaviour in row 13 is from general knowledge. LR-11a must test it.
