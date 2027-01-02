# Step 3 (Web apps): work areas, task cards and order

Status: DRAFT, revised after the architect panel (design section 18.9), branch `s3/spec-3`.
Nothing here is built. The contracts are drafted and CI stays green with them: every new
operation is `x-ruum-status: planned`, with a standard request and isolation and permission cases
in `ruum-testkit`. The decisions are in `docs/decisions/0006-step3-spec.md` (`provisional`), with
the answers to the 24 open questions of `ruum-server-wt/panel/step3-open.md` and the decision
briefs for the person. The two panel reviews are `panel/step3-review-1.md` (security, privacy,
cost; required changes R1 to R15) and `panel/step3-review-2.md` (swarm, order, later steps,
developer experience; RC-1 to RC-15). This revision applies every required change; where the
reviews disagreed, it takes the safer option (0006 names each case).

This page splits step 3 of `docs/DESIGN.md` (section 16) into work areas and task cards for the
swarm (section 18.3). It covers design section 9 (all of it: 9.1 to 9.10), 2.7 (templates), 8.5
(agents and data, where apps touch it), 11.1 and 11.2 (where they touch apps), 17.4, 18.1 to 18.3,
19 (operations) and 21 (costs). It follows the decisions of section 17.4:

| # | Decision | What it means for this step |
|---|---|---|
| 20 | Static and Node.js first, then Python | Runtimes `static` and `node22` in the first wave; `python3.13` is a later card (R-4); `container` is not in step 3. |
| 21 | HTTP, WebSockets, scheduled jobs; uploads through the blob API | The gateway passes WebSockets; `jobs` in `app.yaml` (scheduler: card R-5); the runtime API reads and lists bound files. **App writes to files (uploads) are deferred** to a later additive change of `runtime.openapi.yaml`; in step 3 a file or folder binding is `view` (decision 0006, review RC-6). |
| 22 | Public apps and custom domains only after a Ruum admin approves, per tenant | `Tenant.app_approval` (read-only); `access: public` and `addAppDomain` answer `403` (hints `public_apps_not_allowed`, `custom_domains_not_allowed`) without it; in a team tenant only owners and admins make an app public. The admin console contract is card C-4, before any public app. |
| 23 | Internet through an egress proxy that logs and limits | A small Rust CONNECT proxy behind an `EgressPolicy` trait (decision 0006, open question 5); `egress.allow` narrows it. |
| 24 | No AI gateway in the first version | Apps call model providers through the egress proxy with their own entered secrets. |
| 25 | 1-3 s cold start is fine on cheap plans | Scale to zero (`min_instances: 0`) is the default. |
| 26 | App-level roles | `app_role` in SpiceDB; rights on objects inside an app are the app's own data. |

Step 3 also uses decisions 19 (migrations at deploy time), 30 (previews on a database branch) and
31 (tests block Publish, not the preview: step 4; the stages `build` and `test` are reserved).

## The contracts of step 3

| Contract | File |
|---|---|
| App manifest (`app.yaml`) | `contracts/manifests/app.schema.json` |
| Template, issue content, telemetry privacy file | `contracts/manifests/template.schema.json`, `issue.schema.json`, `telemetry-privacy.schema.json` |
| App gateway, runtime API, tokens | `contracts/apps/` (`README.md`, `gateway.openapi.yaml` with the report origin, `runtime.openapi.yaml`, `user-token.schema.json`, `delegated-token.schema.json`) |
| REST API | `contracts/openapi.yaml`, tags `apps`, `issues`, `templates` (45 operations, each with `x-ruum-area` and `x-ruum-status: planned`; 8 are users only) |
| MCP tools | `contracts/mcp/tools.yaml` (35 tools, not offered while planned; the 8 user-only and the 2 receipt operations are not exposed) |
| SpiceDB schema | `contracts/authz/schema.zed` (app principals, active app roles, `use`, `open_preview`, `deploy`, `publish`, `read_telemetry`, `configure`, `app_api_scope`, `anonymous:*`), `schema.test.yaml` (31 new relationships, 36 new assertions) |
| SQL | `migrations/0011_apps.sql` (draft; the integrator renumbers it if another migration lands first); later steps: `0013_app_host_lookup.sql`, `0014_app_purge_progress.sql` (W2S-4: the stored cursor of the site purge), `0015_app_deployments_app_id_idx.sql` (W2S-4: one `create index concurrently`, outside a transaction), `0016_app_bindings_target_fk.sql` (B-1: drops the foreign key of `app_bindings.target_node_id`, so a bound node can be purged) |
| Journal events | `contracts/events/` (21 step 3 types in `$defs/planned_types`) |

The step 1 and step 2 operations keep their shape. `oasdiff breaking` (CI's check, `--fail-on
ERR`) reports 0 errors; the warnings are the new values of the open response enums `EventType`
and `PrincipalKind`. Additive changes to existing schemas: `Tenant.app_approval` (read-only),
`Limits.apps`, `Usage.apps`, the optional `Error.error.details` (machine-readable details such as
`deployment_id`, `binding`, `pointer`), the `PrincipalKind` value `issue_receipt`; additive text on
`copyNode`, `restoreVersion`, `createTemplate` and `updateProjectPublication`. **No new error
code**: the new refusals use existing codes with hints (`permission_denied` with
`binding_not_allowed`, `public_apps_not_allowed`, `custom_domains_not_allowed`,
`tenant_admin_required`, `publishAppDeployment`; `conflict` with `secret_missing`,
`raw_copy_gone`, `approval_stale`, `slug_retired`), so `ErrorCode` and the web copy do not
change.

**Open enums** (`contracts/README.md`, review RC-4): `PrincipalKind`, `EventType`, the source
kinds and the stage names of a deployment, and the `actor` claim of the user token are open sets.
Clients accept unknown values. The user token is open for later steps: `iss` is the instance's
origin (self-hosting), unknown claims are ignored.

### Planned operations (decision 0004-21)

The rule of step 2 holds unchanged: every step 3 operation carries `x-ruum-status: planned` until
its card builds it; `matrix::PLANNED_OPERATIONS` lists them (57 with the 12 of step 2 that are not
built yet); the card that builds an operation removes its mark and its list entry, runs
`gen-tools.mjs` (its MCP tool appears by itself), and seeds what its standard request needs in
`crates/ruum-testkit/src/fixtures.rs` (the field names stay). The same for event types
(`$defs/planned_types`).

### Operations by area

| Area (`x-ruum-area`) | Operations |
|---|---|
| `apps` | `createApp`, `getApp`, `updateAppSettings`, `listAppDeployments`, `createAppDeployment`, `getAppDeployment`, `getAppDeploymentChanges` (S-107), `publishAppDeployment`, `listAppSecrets`, `setAppSecret` (users only), `rotateAppSecret`, `listAppDomains`, `addAppDomain` (users only), `removeAppDomain`, `listAppApprovals`, `getAppApproval`, `decideAppApproval` (users only) |
| `roles` | `listAppRoles`, `listAppRoleGrants`, `addAppRoleGrant`, `removeAppRoleGrant` |
| `apis` | `listAppApiKeys`, `createAppApiKey` (users only), `revokeAppApiKey` |
| `events` | `listAppEventSubscriptions`, `listAppEventDeliveries`, `redeliverAppEvents`, `replayAppEvents`, `discardAppEvents` (the last three users only); all planned (card R-6d1) |
| `telemetry` | `searchAppLogs`, `getAppMetrics`, `getAppTrace`, `compareAppDeployment`, `listAppTelemetryFields`, `confirmAppTelemetryFields` (users only), `computeAppPseudonym` (users only) |
| `issues` | `createIssue`, `listIssues`, `getIssue`, `updateIssue`, `listIssueEvents`, `createIssueRevealRequest` (users only), `resolveIssueReceipt` (public, token), `decideIssueReveal` (public, token) |
| `templates` | `listTemplates`, `getTemplate`, `createTemplate`, `instantiateTemplate`, `getTemplateSetup` |
| `publication` | `getProjectPublication`, `updateProjectPublication` (users only; waits for restricted folders) |

`getAppDeployment`, `getAppApproval` and `getTemplateSetup` take `wait` (a long poll of at most 30
seconds), so agents do not poll in a loop. The gateway paths (`/.ruum/v1/...` on app origins,
`/.ruum-report/v1/...` on the report origin) and the runtime API (`ruum.internal`) are not in
`openapi.yaml`; their acceptance tests are card **T-6**, written before the gateway code.

### Permission table for web app nodes (design 3.2, 9.2 to 9.4, 11.1)

| Action | Person | Agent (user's right ∩ scope, plus) |
|---|---|---|
| Use a live app (through the gateway) | `use` = `view` on the app node, or any active app role | **not in step 3**: a live host refuses an agent token. Live use waits for a scope flag such as `use_live_apps`, shown in consent (review S1) |
| Open a preview | `open_preview` (today `edit`) | the same, through the gateway with an agent token (audience `ruumapps`) |
| Create an app | `edit` on the folder; guests need `guests_create_resources` | `edit` (scope `max_role` edit) |
| Deploy a preview | `edit` on the app; `view` on the source file or folder; the role of every binding on its target (`binding_not_allowed`) | the same (previews never touch live data) |
| Publish, roll back | `edit`; `manage` on every database that a migration changes | **waits for a person**: `202` with an approval; the agent's user or a manager of the app decides; then the agent calls again with `approval_id` |
| Read publish requests | `edit` | `edit`, only its own requests |
| Read logs, metrics, traces, error events | `edit` | `edit`; personal fields as pseudonyms, secrets as markers, log text untrusted |
| Settings (telemetry mode, raw copy, widget, rollback) | `manage` | `manage`, but never raises `telemetry_mode` to `full` or `raw_copy_days` (`user_required`); may lower them |
| `access: public` | `manage`, owner or admin of a team tenant, platform approval | never (`user_required`) |
| Enter a secret value, turn on `preview` for it | `manage`, users only | never |
| Rotate a generated secret | `manage` | `manage` |
| Custom domain | add: `manage`, owner or admin, platform approval, users only; remove: `manage` | remove only |
| App role grants | `share` on the app, or a holder of the `grants_roles` role | as `addGrant` |
| Partner API keys | create: `manage`, users only; list, revoke: `manage` | list, revoke |
| Confirm telemetry classes | `manage`, users only (also inside `decideAppApproval`) | suggest them in `telemetry-privacy.yaml` |
| Pseudonym of a known value | `edit`, users only, rate limited | never |
| Issues | file: `comment` on the folder (a commenter sets no assignee, status or links; rate limited); read: `view`; change: `edit`; events and report attachments: `edit` | the same |
| Ask a reporter to reveal fields | `edit`, users only | never in step 3 |
| Templates | instantiate: `view` on the template (gallery: anyone signed in) and `edit` on the parent | the same |
| Public project | `manage` on folder and items, owner or admin, platform approval, users only | never |

The order of checks for an agent's publish: the user's right and the scope (`edit`), the
deployer check of every binding (live roles), the secrets that must be set, then the approval
(`202`), then (with `approval_id`) every check again, and the approval's binding to the archive
hash, the parsed manifest and the binding targets resolved at preview time (review S5).

## Shared files (not owned by any area)

As in steps 1 and 2, plus:

| Path | What |
|---|---|
| `contracts/manifests/`, `contracts/apps/` | Contract changes only. |
| `crates/ruum-core/src/apps/mod.rs` | Made by card W-1 with the module tree (`deployments`, `archive`, `bindings`, `roles`, `secrets`, `domains`, `apis`, `approvals`, `settings`, `check`) as empty files, so parallel cards edit only their file (as D-1 did, decision 0004-33). |
| `crates/ruum-core/src/usage/` (the `UsageSink` trait) | Made by W-1: a module border with an in-memory counting sink. Every card emits its own meters as it is built (review RC-10); I-8 only stores and aggregates. |
| `crates/ruum-api/src/routes/apps/mod.rs`, `routes/issues/mod.rs`, `routes/templates/mod.rs` | Made by W-1, X-1 and L-1 with `501` stubs for every handler of their tags and one submodule per card. |
| `crates/ruum-gateway/src/{lib,main}.rs` | Made by G-1a with the module tree (`host`, `session`, `check`, `token`, `static_files`, `proxy`, `telemetry`, `reports`, `domains`) as empty modules, so G-1b, G-2, G-4 and W-5 edit only their file. |
| `crates/ruum-runtime-api/src/{lib,main}.rs` | Made by R-3 with the modules `api`, `internal` (the internal gateway), `scheduler`, `events` as empty files, for G-3, R-5 and R-6. |
| `crates/ruum-core/src/runtime/mod.rs` | The `RuntimeDriver` trait (module border, design 18.1): made by R-1. Signature changes need the agreement of the `runtime` and `apps` areas. |
| `crates/ruum-core/src/runtime/builder.rs` | The `Builder` trait: made by R-1, implemented by R-2b. |
| `crates/ruum-core/src/telemetry/mod.rs` | The `TelemetryStore` and `TelemetryIngest` traits (module border): made by O-1a. |
| `crates/ruum-core/src/privacy/mod.rs` | Step 2's marker types and `Pseudonymizer`; the telemetry classes use them (O-2). Changes need the agreement of the `query` area of step 2. |

Planned marks and generated files: as in step 2 (the integrator keeps both removals and runs
`gen-tools.mjs` and `npm run gen:api` again).

### Processes

Step 3 adds **two** new binaries (decision 0006, open question 1; review RC should-change 8,
taken with the safer split of review R1):

- `ruum-gateway`: the internet-facing app gateway (app origins, previews, custom domains) and the
  report origin paths. It holds **no tenant keys and no general system access**: only the narrow
  system lookups below, SpiceDB checks, the user-token signing key and a small internal API of the
  core.
- `ruum-runtime-api`: everything at `ruum.internal` on the app networks: the runtime API, the
  internal gateway for app-to-app calls, the job scheduler (R-5) and the event delivery to
  subscribers (R-6).

The telemetry processor (question 4) is a role of the existing `ruum-server` binary (`ruum-server
telemetry`), where the tenant keys already are. Library crates as needed.

## How an app runs (the security model)

AI-written code is untrusted code (design 9.5). Eight rules, each with a test:

1. **Isolation.** Production: Kubernetes with the gVisor runtime class in a separate node pool,
   Cilium network policies, scale to zero (Knative Serving or the KEDA HTTP add-on). Laptop: the
   same `RuntimeDriver` trait with a **Docker driver** (one container per instance, no
   privileges, read-only root, a user namespace, seccomp default, no Docker socket, CPU and memory
   limits, one Docker network per app), and **runsc** (Docker with the gVisor runtime) as an
   option of that driver on Linux hosts such as the build server, with its own conformance run.
   One conformance suite runs against every driver (R-1, R-2a). On macOS the sandbox suite may
   skip where Docker Desktop differs, but a skip fails when `CI` is set (backlog T-26).
   **Builds are untrusted code too** (`npm install` runs postinstall scripts; design 10: "run
   builds in the same sandboxed pool as the apps"): the builder runs under the same driver rules
   as an app (rootless BuildKit inside the sandbox, or the build steps as sandbox jobs), with no
   secrets, no bindings, egress only through the proxy, limits on CPU, memory, time and disk, and
   a registry credential that can push once, to its own repository only (review R7).
2. **Network: default deny.** An app sandbox reaches the internal gateway (`ruum.internal`), the
   apps it binds to (through the internal gateway), the egress proxy, and its bound databases
   through **one pooler** (PgBouncer or pgcat) in front of the data cluster, never Postgres
   directly. An app role has `CONNECT` only on its own database (the `pg_hba.conf` lines for the
   app pool name the database together with the role) and **no `EXECUTE` on `ruum_mask.*`**
   (no pseudonym oracle on a masked branch; decisions 0004-24, 0006-8). Never the platform
   database, SpiceDB, OpenBao, Garage, the metadata endpoint or another tenant's sandbox.
   A hostile test (R-2a) tries each from inside a sandbox and from inside a build.
   **The egress proxy knows an app by its network** (decision 0006). On Kubernetes a network is one
   pod's address, which the next pod can get, so there the proxy also asks for the pod's own
   credential, which the pod gets with its launch data (card EGRESS-1; `crates/ruum-egress/README.md`
   "Credentials and leases"). A registration that nobody renews ends after 4 minutes. A build
   reaches the package registry only; an app the hosts of `egress.allow`, or every public host
   without the list, on port 443.
3. **The gateway checks every request** (`contracts/apps/gateway.openapi.yaml`): `use` for live,
   `open_preview` for previews. It removes `Ruum-*` headers, its own cookies (`__Host-ruum_app`
   and every `ruum` name), partner keys and agent tokens from the forwarded request, drops an
   incoming `traceparent` (new trace, the old one as a span link), drops an app's `Set-Cookie`
   for any `ruum` name, and adds a fresh `Ruum-User` token (at most 60 s, EdDSA, a key set apart
   from the API keys). The app session is bound to the app node ID and the environment, not only
   to the host. The apps domain is another registered domain, every app origin is its own site
   (`*.ruumapps.net` on the Public Suffix List), and the gateway's cookies are `__Host-` and per
   origin.
4. **Tokens never cross.** A preview's user token has its own audience
   (`app:<app>/preview/<deployment>`) and `env: preview`; `typ` and `env` are required; the SDK
   checks `iss`, `aud`, `typ`, `env` and `exp`; `exchangeAppUserToken` refuses a token whose `aud`
   or `env` does not match the calling workload, and an `actor` other than `user` or `agent`
   without `delegate`. The internal gateway removes `Authorization` before it forwards an
   app-to-app call, so app B never sees app A's workload token (decision 0006-10; review R2, R3).
5. **No privilege escalation through bindings.** The deployer must hold every binding's role on
   its target (and the right to grant API scopes); for an agent, its user's right ∩ its scope.
   The grant records `granted_by` (decision 0006-3). An app never gets `manage` on a node; in
   step 3 a file or folder binding is `view`.
6. **Previews never touch live data** (decision 30, 0006-5): a preview is a principal of its own;
   its database bindings go to masked branches; other node bindings are capped at `view` (reads
   of live data the deployer can read); API bindings get only the called API's `preview_scopes`;
   an entered secret reaches a preview only when a user with `manage` turned on `preview` for it
   (stored state, never the manifest); previews keep the egress limits and run no jobs.
7. **Secrets are write-only** (design 9.9): `generated` (most), `entered` (a person pastes once);
   the values live only in OpenBao (KV v2, one path per app and name); the running app gets them
   as environment variables at start; no operation, log, journal entry, raw copy, build log,
   stage message or export holds a value: the log shipper redacts the current and previous secret
   values and the workload token by exact match before anything else (review R6); builds get no
   secrets. There is never a database password (bindings with short-lived roles). Honestly: an
   editor who publishes code can read entered secrets through that code; `manage` protects who
   sets a value, not who can use it, and the publish approval is the guard for agents (S7).
8. **An agent's publish waits for a person** (design 11.1, decision 0006-4): an agent can make
   previews freely and ask to publish; the person decides with the preview, the check result and
   the changes in front of them, confirms new telemetry fields and column classes in the same
   step, and that one decision also covers the D-2 migration approvals of the publish.

### Platform secrets and open requests at the gateway (card GW-2; T-5 findings S-2, S-3, S-7)

**Platform secrets.** `ruum-core` has one list of the prefixes of every secret that Ruum hands out
(`identity::secret::PLATFORM_SECRET_PREFIXES`); `random_secret` refuses an unlisted prefix in debug
builds, so a new kind joins the list with its first test. The gateway answers `401` to an
`Authorization` that holds one (as the bearer value, under any scheme, in the user or password of
`Basic`), before the session and the public checks, and logs `gateway.platform_secret_refused` with
the kind and the app, never the value. Only a partner key as the bearer value goes on, to its own
check. What this does not cover: backlog T-495. The same holds for every token that Ruum signed (of
the platform, the runtime API or the gateway): only an agent's token and the token of a
calling app open something, as the bearer value, and no such token reaches an app. All of them use
EdDSA, so the gateway asks the core only about tokens with that algorithm outside `Bearer`. An app's own
tokens, passwords and schemes pass unchanged; a header of another scheme with more than four different
EdDSA tokens gets `401`.

**Open requests.** A request to an app or for a static file takes a place from the time it is sent
until its answer's body and its own body are gone: per app (128), per tenant (256) and in all (1024;
staging: 128, 128, 384), each gateway replica for itself. One visitor of an app has at most 100 of
them (a person, a partner key, a calling app, or the address of an anonymous visitor), so one client
alone cannot close a public app. WebSockets keep their own shares, now also per visitor (64; staging
32); an upgrade that the app answers with an ordinary answer counts there. Over a share the visitor gets `503` with
`Retry-After` and the app is not asked; this never counts for the automatic rollback. There is no
total time limit for an answer, so an app may stream for hours; each open stream keeps one place.
Connections have a cap in all (12288; staging 2048); one that sends nothing for 150 s (longer
than the edge keeps an unused one) or whose visitor takes no byte for 300 s ends.

**Bodies that the gateway reads for itself** (browser telemetry, the report origin and, since card
GATEWAY-3, the code of a sign-in) take no such
place, so they have limits of their own (`own_bodies.rs`); without them a client that never ends its
body could take every connection, of every tenant. The body has a total time of 20 s from the
request's head: over it `408`, and the connection closes. Until the gateway's answer is ready
it keeps a place: telemetry 8 per client address and app, 16 per address over all apps, 32 per tenant,
128 in all; requests for a
report session 8 per address, 64 in all; reports 2 per address, 8 in all; sign-in codes 8 per address
over all apps, 64 per tenant, 128 in all, with a time of 3 s and at most 4 KiB (provisional). They count over all
apps because any serving app's host takes the post before the access check: one address must not
stop the sign-in of other apps. An IPv6 `/48` has twice the places of an address over all apps, of each
kind (provisional). Over a share: `503` with
`Retry-After`. These are far below the connection cap. A report has at most 128 KiB (`413`), because
JSON made for it takes about 130 times its size once parsed. The report page sends no screenshot today;
the card that stores them first bounds the text parts, then raises this limit.

The numbers come from a measurement (`crates/ruum-gateway/examples/open_requests.rs`, build server,
2026-12-22, memory of the gateway's container for each open request):

| Open request | Before | Now |
|---|---|---|
| Quiet stream (server-sent events) | 0.04 MiB | 0.04 MiB |
| Answer that the visitor does not read | 7.9 MiB | 0.5 MiB |
| Upload that the app does not read | 5.8 MiB | 0.5 MiB |
| Both at once | not measured | 1.05 MiB |
| Static file that the visitor does not read | 3.3 MiB | 0.5 MiB |
| WebSocket whose visitor does not read | not measured | 0.3 MiB |

Before, 64 unread answers of one app ended a gateway with staging's 256 MiB, because the kernel
grows the buffers of each connection to megabytes. So a count alone does not help: the gateway now
bounds the buffers of its connections (64 KiB per socket and direction, 64 KiB in hyper, which also
bounds a request's and an answer's head), with one download still at about 450 MiB/s. Staging's
memory limit (960 MiB) covers all places at their worst (`deploy/staging/tests/run.sh` checks the
sum; in it, the sizes of telemetry batches and session requests are calculated, not measured).

**Held call bodies.** The internal gateway's budget of held bytes counts the memory of the bodies
(blocks that never grow), not their length.

### Lookups of values that Ruum does not know (card GATEWAY-LOAD; T-189, G1A-3; the numbers are provisional)

Each new host name, custom domain, session cookie, sign-in code, bearer token and partner key costs the
database or the core a question. So a client that sends a new value with each request could take these from
everybody. Each gateway replica counts for each source (an IPv4 address, or an IPv6 `/64` and its `/48`):

- **Only values that are not valid count**, each once a minute. An office behind one address uses up
  nothing, however many people it has. The limits are in `lookup_limits.rs`.
- **A source over its limit gets `429` with `Retry-After`**, and a page that says what happened and that a
  sign-in stays good. It is never the `401` of a bad key: a partner must not throw a good key away.
- **What was valid in the last hour goes on**, also from the address of a flood. The check itself still runs
  each time, so a sign-out or a revoked key works as fast as before.
- **A burst waits**: a source (also a whole `/48`) has few lookups in progress at once, so it reaches its
  limit before the others are sent. That holds for values that were valid too: while the database or the
  core is slow, one source has only these few questions open. Who gets no turn in 5 s gets the `429`.
- There is no limit per app: with one, anybody could lock out an app's real partners.
- The tokens of calling apps have no count, only few checks in progress at once for each called app. The
  calls of all apps leave the platform through one address, and the gateway cannot tell who made a bad
  token: with a count, one app could lock out another. The core checks the signature before it asks any
  store, and has a rate for each caller that is proven. The checks for all called apps together have a
  bound for each source (64) and for each replica (128).
- A sign-out of a good session counts nowhere.
- A client that asks and hangs up is counted too. A failure of the database or the core is not.
- The recheck of an open WebSocket has no limit: it asks once a second for what the handshake proved.

A full cache of the gateway lets its oldest entries go, never all.

The gateway opens the 4 database connections of its report store at the start and keeps them. While a flood
keeps a gateway busy, a new connection can take longer than a report waits for it (measured in a test).

**A request goes to an app twice only when nothing can happen twice (T-101).** An app can close a kept
connection at the moment when the gateway sends a request into it. The gateway sends the request once more,
on a new connection, only when it is a `GET`, `HEAD` or `OPTIONS` without a body, the connection had
answered before, and not one byte of an answer came. Before a request with a body goes to a cached address
of a sandbox, the gateway makes one connection to see that it runs (P-92).

### App code on the gateway's origin (card GATEWAY-3; deep review GATEWAY-2 to GATEWAY-8, T-243)

App code runs on the same origin as the gateway's own paths. The rules that follow from it:

- **App code never sees a usable sign-in code.** An app could start a sign-in itself (so it knows the
  state and the nonce) and send its visitor through it; with the code it would get a session of the
  visitor. It could read a code in the address of `/.ruum/v1/auth/callback`: of a window that it
  opened, or in the history of its own window, also when the request was too large for the gateway.
  So the code is in no address: the platform's page posts it, and the gateway carries it over to the
  check in `__Host-ruum_code` (`HttpOnly`; the post comes from another site and has no `Lax`
  cookie). A refused callback spends its code, and the state holds only a hash of the nonce. The
  script of a service worker directly under `/` or under `/.ruum/` is replaced by one of the gateway
  that removes the worker, and `Service-Worker-Allowed` is dropped, because such a worker would see
  the post. The price: an app cannot work offline at `/`, only in a folder.
  `web/e2e/appOrigin.e2e.ts` runs the attacks in Chromium. The callback still takes a code in its
  query, for a platform of the release before: remove that in the release after.
- **Rollout of this change.** The rule above holds from the moment that no platform pod of the
  release before runs: until then such a pod still puts codes into addresses. An old gateway
  answers the new post with `404`, and a sign-in that began on an old gateway gets `400` on a new
  one, because its state shows the nonce. So while the pods change, a sign-in can fail and the
  person starts it again. A new gateway works with an old platform, so the gateway first would avoid
  it. The release does not do that (decided by the integration of run 44): `deploy-chart.sh` rolls the core and
  the gateway in one step, and a step with only the gateway would put the new chart's settings on the old
  core. Nobody uses staging, and people who are signed in notice nothing. Before real users: O-92.
- **Workers from before.** A browser that has a worker at `/` from before this rule replaces it at its
  next visit to the app (it looks for a new script after a page load); that visit itself still goes
  through the old worker. A worker in a folder that an app widened to `/` with
  `Service-Worker-Allowed` stays: the browser does not tell the gateway its scope. Only browsers that used staging before this release can have either; there, delete the
  site data. No origin of a real user was ever served without this rule.
- **Cookies are bytes.** One cookie that is not ASCII no longer hides the session. An app's
  `Clear-Site-Data` keeps only `"cache"` and `"storage"`. A script can still push the gateway's
  cookies out of the browser and set its own under these names: nothing may rely on a visit being one
  person's.
- **The path that the app gets is the path that the gateway checked**: unchanged, never with a dot
  segment (`400`), and never one that decodes to `/.ruum/` or `/.ruum-report/` (`404`).
- **The app's `report_widget.enabled` switches reports off**, not only the button: the handoff answers
  `404`, and the core refuses sessions from before. The server's switch is for the button only.
- **The report page shows the app's address** next to its name, as the gateway knows it.

**The time of an upload.** The app has 60 s from the end of the request's body to the head of its answer
(and may leave a waiting body untouched for as long): then `504`. Until the answer begins, the visitor
may pause for 30 s and take 10 minutes in all: then `408`. The last two numbers are provisional (16 MiB,
the largest body, over 0.25 Mbit/s take 9 minutes); an upload keeps its place of the open requests
meanwhile.

**Static files with encoded names.** The gateway decodes the path once and strictly, and the core looks up
the result, also when the letters of the name are composed in another way (macOS). A name with a `%`
cannot be reached, so the deployment fails with a message.

### The sandbox supervisor (backlog I6-20, S-89, S-91; decision 0006 I, provisional)

**Why.** Two gaps of the Kubernetes driver (I6-1) have one cause: the values of a run travel
through Kubernetes objects and files that the platform does not control.

- I6-20: the kubelet writes a pod's raw output to `/var/log/pods` on the node before the
  driver's redactor sees it, so a printed secret or token is on the node's disk (design 9.6,
  8.5: no log holds a secret value).
- S-89 (decision 0008-5): a pod gets its values from a Secret, and the admission rule that binds
  a pod to "its own" Secret reads the `ruum.instance` label, which the pod's creator sets. A
  holder of the runtime ServiceAccount's token can make a pod with another instance's label and
  mount that Secret.

**The design.** A small static program, `ruum-supervisor`, is the first process of every app
sandbox (PID 1 on Kubernetes; the child of Docker's `init` on the Docker driver). It gets the
run's secret values once, through a per-run channel that is not a Kubernetes Secret, starts the
app as its child, and redacts the app's standard output and standard error **before** they reach
the container runtime. The app never holds the container's own output streams.

What redaction protects: an honest app that prints a value by mistake (a stack trace, a debug
line). A compromised app holds its own values and can send them out through the egress proxy
anyway (rule 7 "honestly"), so the supervisor's defenses against a hostile app (below) keep the
node's files clean and stop cross-tenant harm; they do not make a hostile app's own values
secret.

1. **The binary.** Rust, built for `*-unknown-linux-musl` (static: no C library needed in the
   image), with std, `nix` (safe wrappers of the process calls), `serde`/`serde_json`, `time`,
   and `rustls` with the aws-lc-rs provider and `sha2` for the TLS launch channel (backlog
   I620-2; aws-lc's primitives are the binary's only C and assembly code): no async runtime, no
   `unsafe`. The image builds in its Dockerfile's Alpine stage (aws-lc needs a musl C compiler),
   and the Docker tests take the binary from that build. Source: `crates/ruum-runtime/supervisor` (package
   `ruum-supervisor`, about 1 MiB). The redactor is the one of `ruum-core`
   (`runtime::redact::LineRedactor`, compiled into the supervisor from the same file, not a
   copy), so the sandbox and the driver redact with the same code.
   - Kubernetes: a pinned image (by digest) holds only the binary. An init container
     `ruum-supervisor` runs `ruum-supervisor install /ruum/bin/ruum-supervisor`, which copies the
     binary into a memory `emptyDir` (`ruum-bin`). The app container mounts that volume
     **read-only** at `/ruum/bin`, and its `command` is `/ruum/bin/ruum-supervisor run ...`.
   - Docker: the engine's host keeps the binary (`DockerConfig::supervisor`); the driver binds it
     read-only at `/ruum/bin/ruum-supervisor` and sets it as the entrypoint.
   - The app's command is the image's `Entrypoint` followed by the spec's command (or the image's
     `Cmd` when the spec has none), as the runtime would run it. The driver reads the image
     config (Docker: the engine's image inspect; Kubernetes: the manifest and the config blob from
     the registry, each checked against its digest) and puts the command into the launch data.
2. **What the supervisor does**, in order:
   1. `prctl(PR_SET_DUMPABLE, 0)`: its `/proc/<pid>` files belong to root, so the app (same
      user, no `CAP_SYS_PTRACE`) cannot open `/proc/1/fd/1` (the raw output stream),
      `/proc/1/mem` or `/proc/1/environ`, and cannot trace it. As PID 1 of its PID namespace it
      also ignores `SIGKILL` and `SIGSTOP` from the app on Linux. **gVisor does not** (runsc
      release-20261109.0, proven by `crates/ruum-runtime` `tests/supervisor_sandbox.rs` under
      runsc, backlog I620-15): the app's `SIGSTOP` freezes the supervisor (its output stops;
      nothing raw passes, the token stops renewing) and its `SIGKILL` ends the whole sandbox,
      the app with it. Both harm only the app's own run; the non-dumpable `/proc` holds under
      gVisor (the same test, and `ops/gvisor-check.sh` on staging).
   2. Kubernetes: **waits until the network policies hold for the pod** (card SBX-3), before it asks
      for the launch data, so nothing of the app runs earlier. The node's policy agent learns a new
      pod shortly after its containers start. The test is that of the build pods (three rounds in a
      row in which the pod's node and the Kubernetes API give no answer while an allowed path, here
      the supervisor listener, connects), in rounds of 0.1 s (longer where the allowed path connects slowly,
      and at least as long as the slowest answer so far took). It adds 0.3 s to a start whose
      policies hold already, else the time until they do and 0.3 s (measured on a k3s with the
      same agent, 69 starts: median 0.4 s, at most 1.1 s, and once 6 s while the allowed path did not
      connect). After 10 s the start fails as in point 7: the pod took no launch data, so the run ends as
      `killed` (the platform's end, no crash and no rollback) and the next request starts a new
      pod. The bound is the driver's `start_period`, so the wait alone never makes an app unhealthy.
      The first line of the pod's log says how long the wait took; `status.sh --netpol` reads it from
      a pod that is only the release's supervisor.
      The address of the Kubernetes API is the kubelet's, never the app's (point 4). The threads of
      the wait never take a signal that the supervisor forwards (point 6), so a stop soon after a start reaches the app.
      Starts, wakes and jobs go this way; the Docker driver has no such agent and no wait. Then it
      empties `/dev/termination-log`, reads the launch data **once** (below) and checks it:
      at most 256 values, 16 KiB per value, 256 KiB in all (the limits of `ruum-core`'s
      redactor), plus at most 16 workload tokens (the current one and the earlier ones that are
      still valid; so at most 272 entries to redact, and the driver never leaves a valid earlier
      token out to fit), environment names as the spec's, a command.
   3. With a PID limit in the launch data: `setrlimit(RLIMIT_NPROC)` for itself and its children
      (a failure ends the run). Linux counts every thread of the user in the user namespace;
      gVisor counts in its own kernel, one per sandbox. The Docker driver keeps the engine's
      `pids-limit` and sends none (under runc the count spans every container of uid 10001). The
      kubelet's `podPidsLimit` (I6-19) stays the hard bound on staging; the supervisor's limit is
      a second bound, proven under runsc (a fork and a thread check: `tests/supervisor_sandbox.rs`
      on the build server, `ops/gvisor-check.sh` on staging). The kubelet's `podPidsLimit` is
      4096 on staging (`talos/patches/cluster.yaml`, I6-19): under gVisor it bounds the host side
      of a sandbox (the Sentry's and the gofer's threads); the app's processes live in gVisor's
      kernel and only `RLIMIT_NPROC` bounds them.
      With a file size limit in the launch data (Kubernetes; card SBX-2, finding S-1):
      `setrlimit(RLIMIT_FSIZE)`, soft and hard, at the instance's disk limit. The kubelet mounts
      `/dev/termination-log` writable from the node's disk with no size limit and does not count
      it as the pod's storage (measured on staging: 150 MB written, the node's free space 157 MB
      less, the pod's usage unchanged), so without the limit one app could fill the disk that
      etcd uses. Proven under runsc: `tests/file_size.rs`. A build pod's program runs under the
      same limit (at most 512 MiB), set by its shell.
   4. Starts the app with the merged environment (the container's plain environment, then the
      secret values, and `PATH` and `LD_*` of the manifest's `env`: these never reach the
      container's own environment, because the kubelet starts the readiness probe there, beside
      the supervisor and without its limits; the same for the manifest's `KUBERNETES_SERVICE_HOST` and
      `KUBERNETES_SERVICE_PORT`, because the wait of point 2 reads the kubelet's values; as launch data their values are redacted in the app's
      own log like secrets, so a very short value hides that text everywhere there), standard input from `/dev/null`, standard output and standard error as two
      pipes. No other file descriptor is inherited. The supervisor blocks the forwarded signals
      in its own threads, and a child inherits the signal mask (std's `Command` keeps it), so
      the child first runs the supervisor's own `exec` step (`/proc/self/exe exec -- <argv>`),
      which empties the mask and then replaces itself with the app: no `unsafe`, and an app
      that never resets its mask still gets a forwarded `SIGTERM` (Kimi re-check of I6-20,
      finding 1; `tests/binary.rs` reads the app's `SigBlk`).
   5. Reads both pipes, redacts each stream with its own `LineRedactor` (the values: the secret
      values, the previous values, the workload tokens it has seen), cuts lines at 16 KiB, and
      writes the redacted lines to its own standard output and standard error. A rotated token
      joins the set before the app can read it (Kubernetes: the supervisor adds it, then writes
      the token file itself; Docker: the driver writes the file first, and the supervisor reads
      the file again before it lets out any output that came after the change).
   6. Forwards `SIGTERM`, `SIGINT`, `SIGHUP`, `SIGQUIT`, `SIGUSR1`, `SIGUSR2` to the app, reaps
      every child that ends (PID 1's duty), and when the app ends: reads what its children still
      write for 2 s, flushes the redactors, empties `/dev/termination-log` again, and exits with
      the app's exit code (128 + signal for a signal).
   7. A broken launch (no data, a refused credential, data over the limits) exits with code 125
      and one line on standard error that names no value. The Kubernetes driver reports a run
      whose pod never took its launch data as `killed` (the seal's list of launched pods decides,
      not the code, which an app can choose too): it is no crash of the app (card SANDBOX-2).
3. **The launch channel, Docker.** The driver attaches to the container's standard input
   (`OpenStdin`, `StdinOnce`) before each start, writes the launch data as JSON and closes it. The
   supervisor reads standard input to its end before the app exists; the app gets `/dev/null`.
   The secret values leave `Config.Env` (so `GET /containers/{id}/json` no longer shows them)
   and never rest on the engine's disk. The token file stays the driver's (a read-only bind),
   and the Docker driver keeps the log driver `none`, so no runtime log file exists there at
   all. The Docker driver is the laptop's and CI's; the engine API is a root boundary anyway.
4. **The launch channel, Kubernetes** (S-89). No Kubernetes Secret holds a value any more.
   - **The values at rest: the seal.** The record ConfigMap of the instance carries a field
     `sealed`: `v1.<key id>.<nonce>.<ciphertext and tag>` (base64url), AES-256-GCM under the
     **record key** (32 random bytes, a Secret in the namespace `ruum` mounted only into the
     server pods; the runtime ServiceAccount has no right in `ruum`; the key id is the first 8
     bytes of the key's SHA-256). Every seal takes a fresh 96-bit nonce from the operating
     system's random source, also on a retry. A record is sealed a few times in its life (its
     run, each token rotation, each launch), far below the 2^32 messages of random nonces under
     one key; the key changes with a key rotation (a second key id, read for one release).
     - The associated data: `ruum-record-v1`, the record's name, the record's `metadata.uid` and
       the seal's generation. So a seal does not move to another record, and a record deleted
       and made again under the same name (a new uid) does not take an old seal.
     - The sealed data: the secret environment values, the previous values, the current workload
       token and the tokens it replaced (at most 15, still valid until their expiry, so a pod
       made by a wake redacts them too), the app's command, a SHA-256 digest of the record's fixed fields (identity, kind,
       routes, limits, image, command, plain environment, secret names; serialized as one JSON
       object in a fixed order), the **authorized run and the `uid` of its pod**, the uids of pods
       that already took their launch data, and the generation (one more at each seal).
     - Any server process can unseal it, so a wake on another replica or after a restart works.
       A record whose fixed fields do not match the digest is refused: no launch, and the run
       ends as killed.
     - **The pod as it was sent** (card SANDBOX-2, RUNTIME-1). The seal also holds the pod
       object that the driver sent for the authorized run (`sent_pod`; it has no secret value).
       Every launch and token request compares the stored pod with this copy, not with the
       settings of the process that answers. Each release has another supervisor image, so
       before this a sandbox got no new token after a release, and a pod of one release could not
       launch at a replica of the other. The runtime class, the sandbox ServiceAccount and the
       token audience are still the current settings: after a change of one of these, old pods
       are refused. So are pods without the current extra labels, because the sweep would not find
       them. When the record has no room for the copy (a large plain environment is then in it
       twice), the seal leaves the copy out. A seal without the copy (made by the release before) is checked against the
       current settings. The seal keeps fields it does not know, as the record does.
     - **The pod's provenance.** The driver creates the pod first, then seals its `uid` into the
       record (a `resourceVersion` replace; a conflict reads the record again and seals again
       while the run is the same). Only a server process can write that seal, and a pod's `uid`
       is never reused, so the seal names the one pod a server process made for the run. The
       mutable fields of the record (state, run counter, touches, registration) are not trusted
       for a launch: the sealed run and pod `uid` decide.
     - **Rollback.** An attacker who writes ConfigMaps can put an older `sealed` value of the same
       record back. It names an earlier run's pod (gone; `uid`s are never reused) or, within one
       run, an older token: a launch it allows goes only to that run's own pod, and the server
       refuses a generation below the highest any server process has seen for the record (the
       **launch ledger**, backlog I620-9: `runtime_seal_marks` in the platform database, shared by
       every replica, keyed by the instance and the record's `metadata.uid`; also when it seals
       again). The values of an instance never change (a new deployment is a new instance). The
       launches are claimed in the ledger too (`runtime_launches`, one row per pod uid, inserted
       before the answer leaves), so a seal put back that hides a launch opens no second launch
       on any replica or after a restart. A launch is also refused more than 120 s after the app
       container started (the kubelet's `startedAt`, which the pod's creator cannot write). The kubelet writes the status on its own schedule: while
       the app container has no `startedAt` (and has not ended), or the pod no address, the
       answer is `503` and the supervisor asks again; an ended app container is refused. The
       ConfigMap's seal is the encrypted cache of the values; the ledger is the authority of the
       generation and the launches. A claim whose launch surely did not happen is taken back
       (the seal could not be made, every write try lost its race, the record was made again,
       or the API server refused the record write with a status that writes nothing: `4xx`
       other than `404`/`409`, `429`, `503`, or the connection was never made), so the
       supervisor's next ask gets the launch. A launch runs in a task of its own, so this also
       holds when its caller goes away (card SANDBOX-2, RUNTIME-3), and the time limits fit into
       each other (provisional): the claim within 12 s of the request, the write within 18 s, the
       listener's request 20 s, the supervisor's launch request 25 s, a connection 30 s. At most
       1024 launches are in work at once per replica, 256 of one tenant, 512 whose tenant is not
       known yet and 4 of one address (provisional; `429` above that). After a launch that did not
       happen come two clean-ups of 5 s at most: its registration at the egress proxy (card EGRESS-1),
       then its claim. A request that finds a claim younger than 28 s, without its launch in the seal, gets `503`: the claim can still
       be in work and be given back. An older one gets `403`.
       A claim whose write may have gone through (a timeout, a cut answer, `500`, `502`, `504`)
       or whose answer was lost is kept and not answered again (`403`): the run ends as exited
       (exit 125), as for any failed launch. A second launch would cost more than one run. A record's ledger rows go only when the record is
       gone: the sweep (and a failed start) deletes the record, then reads it again, and forgets
       the rows only when no record of that `uid` is left. A finalizer, which a writer of
       ConfigMaps can add, keeps a deleted record readable and writable under its `uid`; such a
       record (`metadata.deletionTimestamp` set) launches nothing, on any replica (Kimi, run 17,
       finding 1). Each request reads the generation mark; only a higher generation writes it.
   - **The pod's identity.** Sandbox pods run as the ServiceAccount `ruum-sandbox` of
     `ruum-apps`, which has no RoleBinding. The pod mounts one projected service account token
     with the audience `ruum-supervisor`, `expirationSeconds: 600` (refreshed by the kubelet), at
     `/ruum/id/token`. The API server does not accept a token of that audience, so it is no
     credential for the Kubernetes API. The kubelet issues it for exactly that pod: it names the
     pod and its `uid`, and the pod's creator can get such a token only for a pod it made, whose
     `uid` is not the sealed one.
   - **The fetch, once.** The supervisor `POST`s to the server's supervisor listener
     (`RUUM_KUBE_SUPERVISOR_LISTEN`, its own port, reached through a Service at an address the
     driver resolves and passes as an argument, because the sandbox has no DNS; the listener has
     its own connection caps, because sandbox code is untrusted: 1024 connections in all, 4 per
     peer address, the headers within 5 s, every connection closed after 30 s) with
     `Authorization: Bearer <projected token>`. `/v1/launch` answers the launch data once per pod
     `uid`: the server seals the pod's `uid` into the list of launched pods before it answers, and
     refuses a second launch for that `uid` (the app, which can read the projected token, starts
     only after the supervisor's launch). `/v1/token` answers only the current workload token; the
     supervisor asks every 30 s, adds a new token to its redactors, then writes the token file
     (`TOKEN_FILE`, a memory `emptyDir`, readable by the app). The server makes the token of each
     run at its launch, and a new one at a token request once the current one is 5 minutes old,
     only for the launched pod of the live run of a deployment that serves (card RT-TOKEN,
     backlog T-277: before it, a run woken after 15 minutes got the instance's expired token).
     A launch of a deployment that no longer serves is refused (`403`). For run tokens, "serves"
     is wider than for requests (card PREV-START, run 36b; bounds of card RT-SEC, run 40): a
     preview in state `running` gets them too while its stored stage `start` runs, for at most
     10 minutes after that stage began (60 s ahead allowed; `PREVIEW_START_LIMIT`, backlog T-308),
     and only with an expiry time that has not passed (the pipeline launches it in that stage);
     and so does a live identity whose deployment has no row yet while the release's record of
     that start is open (`app_release_starts`: the release opens it before the
     start before a release without bindings and ends it when that start ends; it expires after
     10 minutes at the latest; backlog T-307), and it is not the app's live deployment. For 30
     minutes after the migration of that table was installed (the rolling deploy that brings it, when a core of
     the previous release can still make such a start without a record), the earlier rule still
     counts too: a UUIDv7 ID made at most 10 minutes ago. (In a later rollback, such a start of an
     older core that a new core answers is refused: the publish fails and the live version stays.)
     The runtime API still answers
     only a deployment that serves (a `ready` preview, the app's live deployment), so these
     tokens read nothing before the deployment is accepted. A launch keeps a token
     made less than 2 minutes before, so quick wakes do not make more valid tokens than the 16
     kept to redact. The launch answer also carries the run's **token key** (32 random bytes;
     the seal keeps its SHA-256). The supervisor keeps it in its own non-dumpable memory and
     sends it with each token request (`ruum-token-key`); a request without it gets `403`. So
     the app, which can present the projected token too, cannot fetch a token before its
     supervisor redacts it. A run launched by an earlier release (no key in its seal) gets its
     sealed token and no renewal.
   - **The checks of the server**, for each request, all of them, before any value is read.
     Every request (a token renewal with a cached review too) is within the request bounds:
     per tenant 40 a second with a burst of 120, and all tenants together 400 a second with a
     burst of 800, else `503` (Kimi, run 17, re-check finding 1, backlog I620-17). The tenant is
     the one of the token's cached review, or of the address: the sweep lists the sandbox pods
     every `sweep_every` and maps each pod's addresses to its tenant label and uid (a pod being
     deleted is left out; the map is made again from each list, and stays as it is while a list
     fails), and the pre-check adds the pod it found at the address. An entry counts only for
     the pod it names: a token that claims the pod at its own address pays from that pod's
     tenant's share before the pod read; any other claim (an address another pod took over, a
     pod that does not exist) is a request of no known tenant. Those take from the unknown
     addresses' share (100 a second, a burst of 200), which is apart from the bound of all, and
     pay for the pod read only; once the pod's tenant is known the request goes on in that
     tenant's share and the bound of all. A pre-check that fails (the claimed pod does not
     exist, has another uid, is at another address or names no tenant) holds the address for
     30 s: it gets `429` with no pod read and no share spent. A real supervisor's claims never
     fail the pre-check. The driver refuses bounds that cannot serve its instance caps with half
     again as headroom (rounded up): a review per sandbox per review lifetime (60 s) and a
     request per token poll (30 s), per tenant (`max_tenant_instances`) and in all
     (`max_instances`) (second and third re-checks).
     First the cheap ones, which cost the API server no `TokenReview` (backlog I620-12): the
     bearer reads (unverified) as a projected token of `system:serviceaccount:ruum-apps:ruum-sandbox`
     for the audience `ruum-supervisor`, unexpired, naming one pod (`kubernetes.io.pod`) by a
     name in the driver's exact form (`ruum-i-<32 hex>-<run>`) and a uid in UUID form (nothing
     else reaches the API path), and that pod exists with that uid at the connection's peer
     address. Then within the review bounds (per peer address 6 a minute, else `429`; per tenant,
     by the pod's tenant label, 16 a second with a burst of 32, and all peers together 128 a
     second with a burst of 256, else `503`; a refused request spends none of them): a `TokenReview` with `spec.audiences: ["ruum-supervisor"]`, and its
     answer names the same pod and has
     `authenticated: true`, no error, `ruum-supervisor` in `status.audiences`, the user exactly
     `system:serviceaccount:ruum-apps:ruum-sandbox`, and exactly one value in each of the extra
     fields `authentication.kubernetes.io/pod-name` and `authentication.kubernetes.io/pod-uid`;
     the pod of that name exists now, has that `uid`, is not being deleted, and one of its
     `status.podIPs` equals the connection's peer address (the socket's, never a header; IPv4
     mapped forms canonicalized); the record unseals, its digest matches, its sealed run and pod
     `uid` are this pod's, and its generation is not below the highest this process saw (a read
     that is older is read again, because another request of this process can have written in
     between; only a seal that stays older over every try is refused as put back, T-85); and the
     stored pod is the pod the driver makes for that record (`pod::verify`, an exhaustive check:
     every key of the pod spec and of each container must be one the driver sets or one of a
     fixed list of API server defaults, and every value the driver sets must be equal: images by
     digest, the init container's image, command and security context, the supervisor command,
     the mounts with every option, the projected volume's audience, expiry, path and mode, the
     service account, the runtime class, the limits, the host aliases, the termination message
     path and policy, the runtime class's overhead (`RUUM_KUBE_RUNTIME_CLASS_OVERHEAD`, sent as
     `spec.overhead`: the RuntimeClass admission plugin writes the class's into every pod), no
     lifecycle hooks or other probes). The list of defaults is proven against the real API
     server before the driver is turned on: `ops/gvisor-check.sh` sends the driver's sample pod
     as a server-side dry run, and CI holds the committed answer to `pod::verify` (review of
     I6-20, required change 2). Any failure is `403` with no detail
     (the server logs the reason, never a value); a pod whose seal is not written yet gets `503`
     and the supervisor tries again for 60 s. A positive `TokenReview` is kept for at most 60 s
     and never past the token's `exp`, 4096 entries at most; the pod, record and run checks run
     on every request. Requests are limited per peer address.
   - **Transport** (backlog I620-2). A pod's traffic to another node crosses the network
     between the nodes, so the launch channel is **TLS 1.3 with a pinned certificate**
     (`RUUM_KUBE_SUPERVISOR_NETWORK=tls`, staging's setting): every server replica derives the
     same Ed25519 key from the record key (`RecordKey::derive("ruum-supervisor-tls-v1")`) and
     makes the same self-signed certificate (a fixed template; Ed25519 signs deterministically);
     the driver puts the certificate's SHA-256 into the pod's command (`--server-pin`, held by
     the read-back), and the supervisor accepts that certificate only and checks the
     handshake's signature with its key (no CA, no name, no expiry). Chosen over a cluster-wide
     mesh (Talos KubeSpan or the CNI's WireGuard) because it protects exactly this channel with
     no change to the nodes' networking (KubeSpan changes the MTU and routes of every node and
     sends node data to a discovery service), needs no new secret, and is tested end to end in
     CI (`crates/ruum-server` `supervisor.rs`). Plain HTTP stays possible only with
     `RUUM_KUBE_SUPERVISOR_NETWORK=encrypted`, the statement that node-to-node traffic is
     encrypted and authenticated. Within a node, pod traffic does not leave the node; a sandbox
     cannot send as another address (restricted Pod Security: no `NET_RAW`; gVisor's network
     stack).
   - **Network policies.** One ingress rule on the server pods (from `ruum-apps`, only the
     supervisor port) and one egress rule for the sandboxes (to the server pods, only that port).
     kube-proxy does not translate the source address of pod-to-Service traffic, so the peer
     address is the pod's.
   - **Rights.** The runtime Role loses every verb on Secrets and the key ConfigMaps go (the
     record holds what the Secret held). It gains one ClusterRole rule:
     `authentication.k8s.io` `tokenreviews` `create`. The admission policy of `ruum-apps` now
     admits: the service account `ruum-sandbox` only; `automountServiceAccountToken: false`;
     volumes `emptyDir` and one `projected` volume whose only source is a service account token
     with the audience `ruum-supervisor` and `expirationSeconds: 600` (no Secret volume at all);
     no `valueFrom` and no `envFrom`; exactly one init container named `ruum-supervisor` that
     mounts only `ruum-bin`; no ephemeral containers; gVisor; for every container the
     termination message path `/dev/termination-log` and the policy `File`. The runtime
     identity has no `update` or `patch` on `pods` or `pods/status` (`ops/rbac-check.sh` refuses
     each): the launch decision trusts the pod's `status.podIPs` and its app container's
     `startedAt`, so a write there would let a runtime-token holder move a victim pod's address
     to its own.
5. **Rotation and wake.** `rotate_token` runs in the process that follows the instance's log (as
   before): it adds the new token to that process's redactors, then seals it into the record. The
   supervisor gets it at its next `/v1/token`. `wake` makes the next pod, then seals the new run
   and its pod `uid`; the new supervisor fetches the launch data once.
6. **Logs in the driver.** The driver keeps its own redactor on what it reads (defense in depth;
   the conformance suite checks the driver's output). The kubelet's files now hold the
   supervisor's output only.
7. **Known limits.** Exact match only (hex, base64 and other forms pass, rule 7's known limit).
   Each stream has its own redactor: an app that prints the first lines of a multiline value to
   standard output and the rest to standard error can have a reader rebuild it (as in the
   driver, `ruum-core` redact.rs); an honest app prints a value to one stream. A hostile app can
   write its own value into `/dev/termination-log` (4 KiB, kept in the pod's status, which the
   runtime identity reads) and avoid the supervisor's cleanup by ignoring `SIGTERM` until the
   kubelet's `SIGKILL`; it holds the value anyway. It can fill that file up to its disk limit
   (256 MiB of the node's disk for each sandbox, card SBX-2).

**Live log rings (S-91).** Each server process keeps the running instances' rings within a byte
budget (`max_live_log_bytes`, 64 MiB on Kubernetes) and each tenant within a share of it
(`max_tenant_live_log_bytes`, 16 MiB). A line counts its text allocation and its line record.
As a line arrives, a ring whose tenant is past its share drops its own oldest lines (the new line
too when the ring is empty); when the budget in all is past its bound plus one share, the
arriving ring drops its own oldest lines too, so the budget never passes `max_live_log_bytes +
max_tenant_live_log_bytes`. Each sweep brings the budget back under `max_live_log_bytes` by
dropping the oldest lines of the tenant with the most bytes first (its largest ring first), so a
quiet tenant keeps its lines. Ended and scaled-to-zero rings leave the live budget and count to
`max_ended_log_bytes` (128 MiB on Kubernetes) as before: the logs of one process stay below
208 MiB, under the server container's 512 MiB. Redactor memory per instance is bounded by the
secret limits but not part of this budget (backlog row). The Docker driver uses the same budget.

**Threat model.**

| Attacker | Can | Cannot (and why) |
|---|---|---|
| **Holder of the runtime ServiceAccount's token** (stolen from the server pod, or a bug that leaks it) | Create, read, list and delete pods and records in `ruum-apps`; read pod logs and pod status; create `TokenReview`s. End or restart runs and put back older seals (denial of service), read plain environment values and image names in records (as before). | Read a secret value or token: no Secret exists, records hold sealed data, the record key is not in `ruum-apps`. Get values into a pod it made: the launch needs the kubelet's token of the pod whose `uid` a server process sealed for the run, from that pod's address; a pod it makes (also one deleted and made again under the same name) has another `uid`. Change what a run gets: the fixed fields are bound by the sealed digest, the seal by its associated data (record name, record `uid`, generation). Get a second launch of a pod: the launched `uid`s are sealed, and no launch comes later than 120 s after the app's start (alone it gains nothing from a second launch; with the pod's own app, within 120 s and on another replica, see Rollback and backlog I620-9). Read values from logs: the supervisor redacted them before the kubelet wrote them. |
| **Compromised app** (code in the sandbox) | Read its own values and token (rule 7 "honestly"); send them out through the egress proxy; read its projected identity token (a token request without the run's token key, which only the supervisor holds, gets `403`: card RT-TOKEN); write encoded values to its output; write its own value to `/dev/termination-log` (see Known limits); fill its PID limit; under gVisor stop or kill the supervisor (I620-15), which freezes or ends its own run. | Fetch the launch data again (previous values): the launch is once per pod (the ledger). Write raw output to the container runtime: its output is a pipe to the supervisor, which is non-dumpable (no `/proc/1/fd/1`, no ptrace); a killed supervisor ends every process of the sandbox, a stopped one passes nothing. Make the server send unbounded `TokenReview`s: the cheap checks and the review bounds (I620-12). Change the supervisor: read-only mount. Get another pod's values: its token names its own pod. |
| **Node admin** (root on a node; Talos API) | Everything on that node: process memory, environment, projected tokens, kubelet files. | Read a value from `/var/log/pods`: only the supervisor's redacted output is there (exact matches). Out of scope otherwise: admins are the person (decision 0006 E-3); a short kubelet log rotation is still good hygiene. |
| **Compromised server process** | Everything (record key, secret store, token issuer), as before. | Out of scope of this design. |
| **Observer or attacker on the network between nodes** | See that a sandbox talks to the supervisor listener (TLS hides the content). | Read or change launch answers, or impersonate the listener: TLS 1.3 with the pinned certificate (only a holder of the record key has its key). Replay a projected token: TLS hides it, and a token from another address fails the peer check. |

**Turning the Kubernetes driver on again** (decision 0008-5 keeps it off) needs, in order: the
person's decision, the supervisor image published (`images.yml`, I620-1) and pinned by
`ops/deploy-chart.sh`, a release with the launch ledger (migration 0018, I620-9), I6-19's kubelet
PID limit applied, the record key Secret (it also derives the listener's TLS key, I620-2), the
platform changes applied, the live checks of `ops/gvisor-check.sh --supervisor-image` (gVisor,
the kubelet PID limit, the supervisor in the driver's shape: a CRI log canary, non-dumpable
`/proc`, the process and thread limit, the PID 1 signals, I620-3) and `ops/rbac-check.sh live`
(no Secret verb, a forged pod refused by the server), then the switch. The exact steps are in `deploy/staging/README.md` "Turning the Kubernetes runtime
driver on".

### Host names and slugs (review R10, RC-5)

- A preview host is `<short_id>--<app-slug>.<tenant-slug>.ruumapps.net`; `short_id` is 8
  characters of lower-case base32. App slugs are 2 to 53 characters (so the preview label fits in
  63), tenant slugs 2 to 40; neither has `--`, a `-` at either end, or an `xn--` prefix, so no app
  slug can take a preview host.
- **Reserved slugs** (tenant and app): `content`, `www`, `api`, `admin`, `static`, `internal`,
  `ruum`, `status`, `mail`, `report`, `preview`, `app`, `apps`, `auth`, `login`, `id`, `cdn`,
  `assets`, `docs`, `help`, `support`, `blog`, `dev`, `staging`, `test`, `mta-sts`,
  `autoconfig`, every slug shorter than 3 characters, and every slug starting with `_`.
- A tenant slug used once is never given to another tenant (`retired_app_slugs`, kind `tenant`).
- **App addresses belong to their tenant** (card ADDR-1; the person's decision of 2026-12-05,
  item 1, which changes decision 0006 here; the integration records it as decision 0009). An
  app host is `<app-slug>.<tenant-slug>.<apps domain>`, so an app slug is never a reason to
  refuse another tenant, and another tenant's slugs are never visible. Inside the tenant, a
  slug used once is a **former address** after its app is deleted for good
  (`retired_app_slugs`, kind `app`, names the tenant). `createApp` refuses the name's own slug
  when it is a former address (`409 conflict`, hint `slug_retired`, `error.details.slug`, and
  `error.details.used_by_name` for members), and gives it to the new app when a **person** who
  is a member, admin or owner with `manage` on the parent folder asks explicitly
  (`reuse_retired_address: true`; the web UI warns
  "This address was used by <app>. Old links and bookmarks will open the new app." and asks to
  confirm). Agents get `403 user_required`: the decision says a person of the space chooses,
  and an approval subject for it would add a flow for a rare, deliberate act. A trashed app
  keeps its slug (a restore gives it back). A reuse is audited (`app.address_reused`). A reused
  address is the same web origin: the new app's code can read the data that the old app left
  in its visitors' browsers (its own cookies, `localStorage`, IndexedDB, Cache Storage), and
  another member may have written the new app. Platform sessions are safe: the gateway checks
  its session against the resolved app and strips `ruum*` cookies; data that an app set itself
  is not covered (review of ADDR-1, change 5; the warning text is the person's to change).
  The name in `used_by_name` goes to every member, also one with a lower content role: every
  member sees the whole team tree (`team_viewer` in `schema.zed`), so the name was never hidden
  from them; guests and agents never get it. Custom domains are not reusable this way. There is no rename of an app slug yet, so "renamed" in the
  decision applies once one exists.
- **"Moved" page** (card ADDR-1, the tenant's choice): `setAppMovedFrom` (people, members and
  up, `manage` on the target app) adds or removes, one address at a time, former addresses that
  show a small Ruum page "This app has moved to <new address>" with a plain link to the root of
  an app of the same tenant (never a whole-list write, so two editors never undo each other);
  `listRetiredAppAddresses` lists the former addresses. The gateway serves the page itself
  without any sandbox: `200` for `GET` and `HEAD`, `410` for other methods. No `308`: a
  redirect would carry the path and the query (sign-in codes, tokens in links) and replay
  requests at another app without the person seeing it, so the page links to the root only,
  with `Referrer-Policy: no-referrer`. The page names no tenant and nothing about the deleted
  app. It lasts until the slug is reused, the target is deleted for good, or a person removes
  it; it shows nothing while the target is in the trash. The edge's certificate check
  (`app_host_known`) knows the host while it has a page. Audited as `app.address_moved`.
- **Tenant slugs** (decision 0008-1, card S-35): a personal tenant gets a neutral random slug,
  `ws-` and 6 lower-case base32 characters (`ws-7k2m9q`), never one from its name; its owner may
  choose one before the first app (`updateTenant`, `app_slug`; the UI says it is public and
  permanent). A team tenant gets the slug of its name; when another tenant has or had it, the name
  with a random suffix (`<name>-<6 base32>`), never `-2`, `-3`. Tenants that got a slug before
  S-35 keep it.
- A custom domain holds its host across tenants only when verified (`active`); a pending row is
  unique per tenant and expires after 7 days; the TXT proof decides.

### System lookups (review R11)

Five reads find the tenant before any tenant context exists. Each is a narrow function (`SECURITY
DEFINER`, returning only `(tenant_id, id)`, or a lookup table with no other data), never general
system access, and each has a mutation in T-5 (a lookup that returns other columns, or a query
without the system flag):

| Lookup | Key | Who |
|---|---|---|
| host to app and deployment | app slug, tenant slug, short ID | gateway |
| former address to the slug of its "moved" page (`ruum_app_moved_lookup`, migration 0029, card ADDR-1; returns one app slug) | app slug, tenant slug | gateway |
| custom domain to app | host of an `active` domain | gateway |
| partner key to key | `app_api_keys_hash_idx` | gateway |
| receipt token to report | `issue_reports_receipt_idx` | core (`resolveIssueReceipt`) |

Two functions work for all tenants at once and find no tenant for a caller (card GW-FEED,
migration 0098). `ruum_gateway_invalidations_read` returns the rows of the feed of changes for the
gateways: IDs, kinds, host names and the tenant slug. `ruum_gateway_invalidations_sweep` deletes the
rows that are older than five minutes. Only the core may execute them. The gateway gets the
feed over the internal listener, with its own token.

### Deploy, publish, roll back

```
agent / person           platform (apps area)                    runtime / gateway
  | createAppDeployment   |                                        |
  |---------------------->| unpack (limits) -> validate (schema,   |
  |                       | provider rules) -> bindings (resolve,  |
  |<-- 422/403 at once ---| deployer check)   [before the answer]  |
  |<-- 202 (preview) -----| -> branches for dbs -> migrations      |
  |                       | -> image (static to Garage; node22:    |
  |                       |    the builder, in the sandbox) ------>| start (driver)
  |                       | -> check (health, headless browser) <--|
  | getAppDeployment?wait | state ready, check result, stage errors|
  | publishAppDeployment  | person: go on; agent: 202 approval     |
  |---------------------->| live bindings, migrations on live      |
  |                       | (restore point, one transaction each), |
  |                       | new version (app_release_v1) --------->| start live, check, switch
  |                       |                                        | traffic; old one stops
  |                       | auto rollback on server-side errors    |
```

A version of a web app node is one **live** deployment (encoding `app_release_v1`: the archive's
chunk list and the parsed manifest; decision 0006-2), so `listVersions` is the release history and
`restoreVersion` is a rollback (people; agents use `publishAppDeployment`, and the `403` names the
deployment in `error.details.deployment_id`). Previews are rows of `app_deployments` only; their
archives stay in the blob store while the preview exists. A new preview with the same `draft`
label supersedes the older one. A rollback across a migration needs `force` and leaves the
database as it is (forward-only migrations; the approval page and the CLI say "this rollback keeps
the database schema of version N"). Decided, not built: only the live version and the last 10 stay
available to go back to (decision 0011-2, card IMAGE-LIFE); today every version does.

**Migrations at publish as built (W-3a-m, run 27)**: the publish reads the deployment's
migrations from its archive and checks them before the live switch lock (targets, changed
checksums, `manage` on the live database for a person, the approval's list for an agent, the D-2
statement rules), then runs them inside the switch: per live database one batch under its
migration lock, a `before_migration` restore point before the first new migration, each migration
in its own transaction. A migration that ran on live never runs again; a changed one is `409`
(`migration_changed`). If a migration or a later step (live hooks, the release write) fails, the
earlier migrations of the publish are undone by D-4's in-place restore job of the publish's restore
point (a safety point first, the `database.restore_started` event with `trigger: publish_failed`),
their rows are marked `rolled_back` in the transaction of the restore's outcome, and the publish
answers the stage error (`422 migration_failed`, `409`, `504 migrations_too_slow`, `503`) with
`details.rollback` per database (`restored`, `kept`, `restore_failed`, `recovering`). The live
deployment does not change. Without room for the safety point the migrations are **kept** (rows
`applied`), never restored without it (backlog P-193). A run whose outcome is unknown fences its
name (`migration_outcome_unknown`) until a restore marks it `rolled_back` (T-205). An agent's
approval lists the migrations, the planned and unconfirmed columns, and for a forced rollback across
a migration `changes.force` and `changes.force_across`; the decider's column classes are confirmed
as the decider (W3B-5, a `MigrationRun` field decided elsewhere). `restoreVersion` across a
migration is always refused (use `publishAppDeployment` with `force`). Migration 0037
(`app_deployments.migrations`).

**A publish ends whole, a preview ends (PUBLISH-2, run 43)**: a publish and a restore of an app
version run in a task of their own, so a closed tab or the request limit of the server (120
seconds, `408`) ends only the wait for the answer. A server that shuts down waits for these tasks
and for the stages of previews within its grace time. For a server that stops anyway, a release
writes a record under the live switch before it changes the live side (`app_release_runs`,
migration 0084) and deletes it at its end. The preview sweeper (every 5 minutes, and at the
start of a server) takes the live switch of each app with a record. When it gets the switch, no
release runs, so the release was cut off. Then the sweeper does this:

- It writes the role flags and the secret options of the live manifest again.
- It gives the live grants that miss, with the rights the publisher has now. When the release did not
  go live, it does so only if the version that was live when it began still is, and had all its
  grants then. For an agent's publish and for an automatic rollback it gives no grants: an issue of
  the app asks a person to publish the live version again. It grants on the nodes that the record
  names, never on what a path of `app.yaml` names by then.
- It never undoes a migration that the cut release committed. When the release did not go live, an
  issue of the app names the migrations that ran or may have run (severity `critical`, one per
  release and list). It leaves out the ones that the version which is live by then has too. A later publish
  does not delete the record, so it does not hide the issue.

A release that fails (and is not cut off) gives back the live grants that it ended in the same way,
before it answers. When that fails, its record stays for the sweeper.

An app in the trash gets nothing back; the migrations of its cut release are told
after the restore. An app that was in the trash since the
release began gets nothing back either, also when a server of an earlier release ran the trash hook, and a
publish that waited meanwhile is refused (`409`). A trash ends the approvals that a person gave before it
(`app_approvals.trash_seq`: the order in the journal decides, not the clocks), and a publish or a deploy that
was asked for before it. The trash ends the grants at once, and
again under the live switch, so a release or a repair that runs at that moment leaves no grant. When
the switch stays busy for 5 seconds, the hook answers `503` and is delivered again.

A repair that fails is tried again in each round, until it passes or the app goes to the trash. After
24 hours (provisional) an issue tells a person what is missing, for example because the publisher may
not give the access any more. The record also stays until that issue is written.

The live switch is a lock on a database connection, and a release does not see it when that connection
breaks. So a record has an owner (`owner_id`): the release first, then the sweep that takes it over. The
grants, the revocations and the switch of a release check in their own transaction that the record is
still theirs (and lock the app's node, so a trash comes before or after the write), and a newer release
takes the older records of its app. A release that lost its switch then
writes nothing more after a sweep, a newer release or the trash (`409`). Migrations, role flags and
secret options are not in one transaction with the record. So a release looks at the record before each
migration, and locks it while it restores a database (a sweep, a newer release and the trash wait 5
seconds and try again later). These locks have a pool of their own (`RUN_HOLD_CONNECTIONS`), at least as
large as that of the live switches, so releases at the same time never wait for each other there. One that lost it restores no database (the live app went on writing) and repairs nothing:
it leaves a new record, and the sweeper puts the app right.

The stages of a preview run under a lease (`app_deployments.run_lease_until`, 10 minutes, renewed every
minute, for at most 2 hours; provisional). A server that cannot renew the lease stops the stages
one minute before it runs out, and no stage begins for a preview that has ended. The sweeper ends a preview whose lease ran out as `failed`
(reason and hint `interrupted`, the app as actor), and its grants, files, image and secrets end like
those of an expired one. A running preview without a lease is from the release before. The sweeper only
counts and logs those older than 2 hours, because their files would go; with
`RUUM_APPS_END_OLD_PREVIEWS=true` it ends them too (the owner decides, off by default).

**Who confirms the classes of new columns (PUBLISH-2)**: the classes in the headers of the
migrations are suggestions in every publish, also when a person deployed the preview (that person
may publish an agent's file). A person confirms them with `classes` in `publishAppDeployment`: the
web dialog sends the list, and a list that misses a column answers `409`, hint `classes_needed`,
with the columns, before anything runs. A publish without `classes` (the CLI, an older client)
leaves the columns unconfirmed, so `personal`. A column that is there already and that a migration
only names with `IF NOT EXISTS` is not in the list, and no decision changes its class.

**What an approval says (PUBLISH-2)**: `AppApproval.changes` also has `roles_changed` (the powers
`default` and `grants_roles` of a role, before and after), `runtime`, `source` (another folder),
`egress` (the internet addresses that the server may reach) and `jobs_changed` (scheduled jobs).
The approval is bound to them. A request that was made before the server knew these keys is stale,
and the agent asks again. A server of the release before refuses the approval of a new request too
(the bound manifest hash has a version), so a rollout never uses one by the old rules.

**APIs, secrets and log fields (APPROVER)**: `changes` also has `apis_changed` (the outside
interfaces of `apis` in app.yaml with all their terms, before and after), `secrets_added` and
`secrets_removed`. The approval names and binds them, and both publish dialogs show them.
**The summary before a person's own publish (CHANGESUM, S-107)**: `getAppDeploymentChanges` gives the same
`changes`, worked out by the server for the eyes of the caller (`edit` on the app). What the caller may not
see is only counted (`hidden`: a kind, a number and the kind of person to ask). The answer has a
`summary_hash`, a keyed hash over all that the publish changes, also what is hidden. The page sends it with
`publishAppDeployment`; when the publish would change something else by then, the answer is `409`, hint
`summary_stale`, and nothing runs. The server checks it before the publish and again under the live switch. A
publish without the hash (the CLI, an older page) works as before. Summaries read archives in slots of their
own (two for each server, one for each space), so they never hold up a publish.
`unconfirmed_telemetry_fields` is the real number of log fields that nobody confirmed. It is not bound,
because a field can come in at any time; an unconfirmed field stays at least `personal`.
A decision to approve changes the bound hash too, so an approval works only when the server that
made the request, the one that took the decision and the one that publishes know the same rules.
An approval also names the version of the review rules that the page was written for (`review_rules`);
a page that stayed open during an update names an older one, or none, and gets `409`, hint
`approval_stale`. The page shows the unconfirmed fields of now, and offers only the classes that the
server takes (`TelemetryField.confirmable_classes`): a metric label is recorded or left out.

The **source** of a deployment is a file (an archive) or a **folder** (the platform packs the
head versions of its files, review RC-1). An agent with only MCP tools deploys with `write_file`
and then `createAppDeployment` with `source.kind: folder`. `AppDeployment.source` names the file
versions that are deployed. Step 4 adds `source.kind: build`.

The **automatic rollback** (design 9.6, layer 1 of design 19.1: no agent in the loop) compares the
server-side error rate (the gateway's `5xx` answers, the runtime's crashes and failed health
checks; **never browser events**, which anyone can send to a public app) in the 15 minutes after a
publish with the hour before; above `auto_rollback.error_rate_factor` (default 3) and above 1 %,
it publishes the previous live deployment and writes `app.rolled_back` (reason `error_rate`, actor
the app), then tells the session (step 5) and opens an issue.

**Restart after an end (card SANDBOX-2, RUNTIME-2; the numbers are provisional).** An instance of
a serving deployment that ended by itself is replaced at the next request; nothing below the
sandbox directory restarts an app. The state is in the shared slot (`sandbox_slots`, migration
0071), so all replicas agree, and the database clock decides (`RestartPolicy`):

- After a **crash of the app** (an exit with any code, out of memory) the first restart comes at
  once, the next ones 10 s, 30 s, 2 minutes and then 5 minutes after the restart before. Until
  then the answer is `crashed` (`502`). A crash 10 minutes or more after the last restart counts as
  the first one again.
- After an **end that the platform caused** (`Killed`: a lost or drained node, a deleted pod, a
  launch or wake that failed) the next restart waits at most 5 s after the last one. The answer
  is `starting`, and it is no crash. After a start that failed, a replica starts nothing for that
  deployment for the same 5 s, also when the start could not be recorded (this wait is per
  replica, not in the slot). A service that ends while its pod is being deleted counts
  here, whatever its exit code; one that ended at least a second before the delete came is a
  crash. An eviction by the kubelet (node pressure, or an app that fills
  its `/tmp`) counts as a crash when the container shows an exit code: the two look the same.
- A pod that is still being deleted 60 s after it should have gone (its node does not answer)
  ends its run as killed. The old process may still run on that node for a time, without an
  address at the gateway and without egress, beside the new instance.
- A wake that surely made no pod leaves the instance scaled to zero.
- The slot keeps the last crashed instance, so the automatic rollback counts a crash that was
  replaced before the watcher looked.

**The database password of an instance (card DB-RENEW; the numbers are provisional).** An instance
gets its database password in its environment at its start, and a wake keeps the values of the start.
A password lives 24 hours. So the sandbox directory replaces an instance of an app that has a database
binding (`apps/renewal.rs`); its age is the time in its ID:

- **Asleep and 20 hours old or older:** a request does not wake it. It is stopped and a new one starts.
  This holds for both places that wake (the instance a replica knows, and the one it finds in the
  shared slot). When the bindings cannot be read, nothing is woken and the answer is `starting`.
- **Running:** the sweep replaces it at an age between 20 and 23 hours. The age is fixed for each
  instance, so apps that started together are not all replaced together; at most 10 in one sweep of one
  replica, those that it tried a short time ago last, so instances that cannot be stopped do not hold up others. A request that finds an instance older than 23 hours replaces it too (while the runtime
  cannot stop it, no request goes to it), also when it waited for a start or a wake of that instance. The old instance stops first (its requests have the stop
  time to end), then the new one starts at once; the gateway holds new requests meanwhile. Open
  WebSockets close, and clients connect again.
- The claim of the slot names the old instance, so several replicas make one new instance.
- An app without a database binding is never replaced for this reason.
- The clock of the data cluster ends the password. The clocks of the servers may differ from it and
  from each other by up to 45 minutes (an hour is left at 23 hours).
- A role that goes from one version of an app to another gets a new name (card DB-GATE), so a login of the
  version before that is still in progress is refused at its end. A start never waits for such a login. The
  rights stay: they belong to the role, not to its name.
- Each repair ends the sessions on a password that has ended, also when no other password of the app works: an
  app whose instance could not be replaced in time loses its database (T-621). Sessions that do not end are an error of the repair, after
  the rest of its work. A role or a database whose repair fails does not stop the others.

**Making and copying a database (card DBCOPY; the numbers are provisional).** Each new database, branch
or copy has one row in `database_copy_jobs` (migration 0094) until it is made. So a server that stops in
the middle leaves `ready` or `failed`, never `provisioning` for ever.

- **One server works at a time.** It holds the job with a lease of 60 seconds by the clock of the platform
  database and renews it every 20 seconds. The rows of the new database are written only under the lease.
  Every server asks for jobs without a holder every 15 seconds (one query on a partial index).
- **Three tries.** The second waits 30 seconds, the third 2 minutes. Then the node is `failed`, and its text
  says to make, branch or copy the database again. When the clean-up after them does not end (the engine
  does not answer), the node is `failed` after 13 tries in all, and the job goes on every 30 minutes until
  the half copy is gone and the source is open.
- **A branch whose job was not written** (the platform database did not answer) is sent again two times, then
  it is `failed` at once.
- **What is dropped.** The name of an engine database is written into the job before the engine makes it, and
  each try has a new name. A later try, the end of the job and a purge drop these names only. A database that
  was handed out gets a mark in the engine and is never dropped as a half-made one. The hourly look sets a
  mark that is missing on each database that a `databases` row names (of an earlier release, or of a server
  that stopped before it set the mark).
- **The source.** A copy that was cut off can leave its source closed for connections. The next try opens it
  again, while it holds the source's migration lock and only when no restore of the source is open. The commit asks
  for that lock after it copied the list of applied migrations, so the list matches the schema of the copy.
- **Defaults.** A masked copy and a copy of the schema only keep no default on a column of a view. A domain
  that a `personal` or `secret` column uses loses its default too, also for the `normal` columns that use it,
  and so does a domain that no table uses. Set them again in the copy where they are needed. A default on a
  `normal` column of a table stays.
- **The trash.** A database that goes to the trash while it is made ends `suspended`.
- **The release before** makes databases without a job. This release waits for them: a copy or a branch
  without a job and without a database fails after 24 hours. When both make one, the row that is written first
  wins. A database of the release before whose version was never reported gets its lens from the newest
  manifest before it is `ready`. After a rollback the release before does not see the jobs: a copy on the way
  stays `provisioning`, as after each restart of that release, until this release runs again and ends it.
- **A purge waits for the job.** While the job runs, the `purged` hook answers `503` and is sent again: only
  the job knows the name of a database that a server makes right now. The holder, or the next one, sees
  that the node was purged, drops the database and ends the job. A row that the release before wrote after
  the hook ended goes too.
- **Unknown engine databases** (no row and no running job names them) are counted and named in the log every
  hour. They are dropped only with `RUUM_DATABASE_ORPHANS=drop`; see the runbook `database.restore`.
- **Migrations.** Each run first writes a `failed` row with an open outcome (D2-5). `listDatabaseMigrations`
  leaves it out while the run goes on (while the database's migration lock is busy). When the server stopped, the row stays and a person checks the
  database.

**Open connections keep an app awake (card LR-2; the numbers are provisional).** The core touches an
instance when it routes a request to it, and an app sleeps 15 minutes after its last touch. An app that
lives on one WebSocket or one long answer gets no further request. So each gateway replica notes when
data moves on an open connection of a sandbox, and tells the core once a minute, one item per deployment
(`POST /internal/gateway/v1/activity`, with the gateway's credential; at most 500 items in one report).
The core then touches the running instance and moves its place under the workspace limit on, as a request
does.

| Counts as data | Does not count |
|---|---|
| WebSocket text, binary and continuation frames, both ways | ping, pong and close frames |
| bytes of a request's body and of an answer's body | in `text/event-stream`: comment lines (`:`) and empty lines |

- **A connection without data keeps nothing awake.** The app sleeps after its idle time, and the
  connection ends. An app that sends its own heartbeats as data stays awake: Ruum cannot tell them from
  use. The gateway cannot read a compressed event stream, so all its bytes count.
- **A report starts and wakes nothing.** The core reads its own records: the deployment must serve, the
  app must not be in the trash, no usage cap may stop it, and the shared slot must name an instance that
  runs. So a new release, the trash and a cap stop an app however busy its connections are. It also keeps
  no instance awake that is past the last age of its database password, and none whose place under the
  workspace limit ran out and went to another app.
- A report can reach any server replica. The shared slot names the instance, and the replica then keeps it
  in its own map, so its sweep sees it (also for the replacement before the database password ends).
- When the core does not answer, or cannot look at every item within 20 s, the gateway sends the items
  again with the next report, in another order, until the data is 5 minutes old. An app sleeps only after about 14 minutes of failures.
- An item holds the age of the data, not a time, so the clocks may differ.
- The first minute of a connection is not reported: the request that opened it touched the app. So short
  requests cost nothing. An app sleeps at most about a minute later than 15 minutes after its last data
  (5 minutes when the core failed).
- App-to-app calls through the runtime API end within 30 s, and the job scheduler asks for the instance
  of a run again while it runs. Neither needs a report.

Measured on the build server (debug build, Postgres, the in-memory runtime, 8 items at a time): the core's
work for a report of 256 active apps takes 0.6 s, and 0.9 s on a replica that never saw them. The calls to
Kubernetes come on top; they are not measured.

**Open connections and a removed right (card LR-3; the numbers are provisional).** The gateway asks again
about every second whether an open WebSocket, or an answer of an app's own code that is open for more than
about 4 s, is still allowed (`crates/ruum-gateway/src/recheck.rs`). This holds for a
file of a static app too, when it is larger than the send buffer of a connection (64 KiB), or when it begins
more than 3 to 4 s after its check (then it waits for one question). Any other file is sent at once and asks nothing.

- **A removed right ends such a connection within 5 s**: a role, a sign-in, a public approval, a partner key or a binding.
  An answer breaks off, so a download never looks complete (an HTTP/1.0 client cannot tell). A visitor
  that lost the right while the app woke up or held the request gets the `403` and nothing of the app.
- **The exception is a core that answers nobody.** The last "yes" then holds for 7 to 10 s, so that a
  rollout of the core cuts nothing that is already open. A right that was removed just before ends after at most 13 s, or 15 s
  when the last answer of the core took its full 5 s. New requests get `503` in this time.
  A slow call can still lose its answer then: when the app begins to answer more than about 7 to 10 s after
  the request came, and the core refuses the first question at that moment, the visitor gets `503` although
  the app did the work (T-622).
- **A release does not cut an answer.** It ends when the old instance stops. A WebSocket closes with
  `1012` within 3 s after the gateway sees the release, so that not all clients come back at once.
- **A call of another app goes on when its 60 s `app_binding` token ends**, and over a release of the
  calling app that keeps the binding: the token says who may begin a call. A new call with it gets `401`.
  So a call that an app makes for a person also goes on after that person signs out, until the person loses the
  right to use the called app or the binding ends (question for the person: P-294).
- **The token of an agent (15 minutes, previews only) does end its open answers.** The core does not ask
  at each check whether the agent's key or sign-in was withdrawn, so the token's end is that limit.

| Close code of the gateway | When |
|---|---|
| `1001` | the app went to sleep or ended without a close frame, or 10 minutes without traffic |
| `1008` | the right is gone, or the core answered nobody for too long |
| `1012` | the address serves another release now: connect again |

The app's own close frame goes through as it is, and no second one follows.

**The old instance at a release (card LR-4; the numbers are provisional).** New requests go to the new
version at once. When an instance of the old version runs, the server that releases starts the new one,
and the old one goes on with the calls that it has.

| When | The old instance stops |
|---|---|
| the new instance is healthy | then |
| it is not healthy | 60 s after the release |
| it only starts, so it most likely waits for room on a node | 15 s after the release |
| the workspace has no free place for it | at once, and the new one takes the place |
| the platform rolled back a broken version | at once |

- A stop gives the app `SIGTERM` and 10 s. So two versions run for up to about 70 s. An app that may
  exist only once needs a lock in its database.
- An app that sleeps stays asleep. In a space that its usage cap stops, no new instance starts.
- **The second line is the sweep of each server (every 30 s).** It reads the slots of retired deployments
  from the store, 100 at a time, also those of a server process that is gone. The old instance then stops
  within about 100 s; after more releases in that time, within about 130 s. With more than 100 such slots it
  takes one sweep for each 100. A start whose process ended has a lease of 90 s, and ends at the sweep
  after it, also within about 130 s. The third line is the idle time of the app.
- **A full workspace whose releasing server process ends in that minute** (or was a server of the release
  before LR-4): no server hands the place over, so the sweep keeps the old instance for its 60 s, and the
  new version finds no place until then. The app is down for 60 to 90 s; before, it was 0 to 30 s.
- **While servers of the release before LR-4 still run**, their sweep stops an old instance that they know
  0 to 30 s after a release, as before. A long answer or an upload can then break off, and the person tries again.
- On a node with room for one instance of the app it is down for about 15 s and its start. Before, it was
  0 to 30 s and its start (measured with the Kubernetes driver and a test API server: 15.1 to 15.3 s now,
  0.1 to 30.1 s before).

**Whether an app may run now (card TRASHSTOP).** One rule, `ruum_core::apps::run_gate`, looks at the trash
(also of a folder above the app), the state of the app, the usage caps, and whether the deployment serves.
Every way asks it: a request, a start, the sweep, a new workload token, the runtime API, a call between apps, a
binding token, the scheduled jobs, the start of a preview, the start before a release, and the gateway's
questions about a deployment, an agent, a report, a session, a login and a partner key. A usage cap does not
turn away a login, a session or a partner key: the visitor comes to the page that says so.

| The app | What happens |
|---|---|
| goes to the trash | its instances (live and previews) stop at once; no request, start or token from that moment |
| is restored | it starts at the next visit |
| is purged | the purge first stops every instance, and deletes the rows only after that |
| is in a space over the cap for previews | its previews stop, the live version goes on |
| is in a space over the cap of the space | everything stops, also an app that has only previews or that is restored then |

- The slots in the database say what runs, so a server that started later stops it too. When a stop fails, the
  sweep of every server (every 30 s) tries again.
- **A purge waits for the runtime.** While it does not answer, or a start is under way, the purge fails and the
  platform delivers it again (after 10 s, later up to an hour). The rows are the note of what still runs. The app
  is gone for everybody during that time, and it serves nothing.
- **When the database does not answer**, an instance that runs still gets requests for 30 s after the last
  answer. Nothing starts, wakes or stops, and a token renewal is tried again while the old token holds. Every
  other way refuses with an error.
- **The start before a release** has no deployment yet. Its own record names it, so the trash, the sweep and
  the purge find its instance too. When the server that started it ends, the record runs out, and the next sweep
  stops the instance and then ends the record.
- The cost: a warm request through the gateway makes three small reads, as before. A token renewal makes three
  instead of two, once in five minutes for each instance.

**The state of apps and issues, and their hooks (card PROVSAFE; the numbers are provisional).**

- **The next generation counts from the stored one**, as for databases, and never from a clock. When another
  report comes first, the server reads the row and decides again. After eight tries it answers an error, and the
  hook comes again. The answer of a create counts only while the node has no report.
- **A report applies only when its number is higher than the stored one.** During a rolling deploy this holds for
  the servers of both releases, and this release counts on from any stored number, however high.
- **An answer about a version** does not change the state that a hook gave the item (suspended, deleted).
- **A purge that cannot finish** because something still refers to the item is not done: the hook comes again
  with the usual waits, and the item keeps its place in the plan until it is gone.
- **Turns.** The delivery of hooks works on three spaces at a time. A turn starts nothing more after 5 s or 10
  hooks, and then the next space has its turn: the one that had none for longest, also in the next round. The
  order of the hooks of one item does not change.
- **The alarm.** Each server counts once a minute what waits. A delete hook that waits longer than an hour, or
  a hook that was tried 10 times or more, writes an error line. `deploy/staging/ops/error-log-check.sh` fails at
  one such line, whatever its threshold. `release.sh` runs this check after the deploy, so a hook that waits
  since before the release ends the release as failed, although the new version is live; a rollback does not
  repair it. The check reads the logs of the running pods: it passes again when the hook is done and the server
  pods have started again. The digest of run 56 has the query that finds such a hook before a release.

**Limits of the reveal requests (card PROVSAFE; provisional).** One open request per field: the next one for this
field waits for the reporter's answer (`409 conflict`, hint `field_already_asked`). A person makes at most 50 in
an hour, and a space at most 500 (`429 rate_limited`), as for share mails.

**The audit export (card PROVSAFE; provisional).** The first page is read before the `200`, so a cursor that is not
valid is a `400`. Before each later page the caller must still be an admin. The whole export ends after 10
minutes; the client then sees a cut answer, and asks for a shorter time.

**Always-on apps (cards LR-5a, LR-5b and ALWAYSON2; off by default, the numbers are provisional).** An author writes
`resources.min_instances: 1` in `app.yaml`, and one instance of the live version runs also without a visitor.
`RUUM_APPS_ALWAYS_ON=on` turns it on: the keeper (`ruum_core::apps::keeper`) runs in each server process, and
only then a manifest may ask for it. The setting stays off until the staging check below has passed.

What an author sees:

- **With the setting off** (today) a `node22` app with `min_instances` above 0 does not deploy: `409 conflict`,
  hint `runtime_not_ready`, pointer `/resources/min_instances`. That is the answer from before the card. The app
  would sleep, against what its manifest says, so it is not taken in silence. Everything that deployed
  before still deploys: `min_instances: 0`, `max_instances` above 1, and a static site, for which the number
  means nothing.
- **With the setting on**, `min_instances: 1` deploys on the Team plan. The other plans get `422` as before. `2`
  or more is refused (`409 conflict`, hint `runtime_not_ready`). `max_instances` above 1 deploys, but the platform
  runs one instance. `1.0` counts as `1`, and `memory_mb` and `health.timeout_seconds` read `256.0` as `256`.
- **A preview** sleeps like every other one. Its stage `start` says so.
- **One always-on app per space.** The publish of a second one is `403 plan_limit_reached`
  (`details.limit: always_on_apps`), before anything changes, also for an agent, before a person is asked. The
  answer does not name the other app. An app whose live version asks for it already can always publish its
  next version.
- **The status of the app** says why it does not run: `always_on_waiting` (another app has the place, the plan or
  the server does not allow it, every place of the space is taken, or it starts soon) or `always_on_backoff` (it
  crashes again and again). The state is `degraded` when the app should run and cannot, else `ready`.
  A wait that only one server process knows (a start that failed, an unhealthy instance) reads as "starts soon".
  A reader without `edit` gets the reason and one neutral text for it. The state follows from the reason, so it
  tells nothing about the other apps, the plan or the places of the space.
- **A rollback always goes through**, of a person, of an agent after the approval, and automatic. In an incident
  a working version matters more. When another app has the place, the app works like an ordinary one: it sleeps,
  it starts at a visit, and its status says `always_on_waiting`.

The rules:

- The keeper of each server looks every 30 s. It touches a running instance every 3 minutes. It starts one
  that sleeps or ended, also after a publish and after a restart of the server.
- **The instance keeps its idle timer.** So when the keeper is off, or the version is no longer live, the
  instance sleeps after its idle time.
- **Who is kept:** the plan allows it (Team), and only the oldest always-on app of the space that may run now
  by the rule above. An app in the trash or over a cap takes no place. This is asked again before each start.
  An app that a rollback made always on while another one had the place waits behind that one, also when it is
  older (`app_deployments.always_on_waits_since`, migration 0107). It gets the place when that one gives it up.
  Previews are never kept.
- **The limit** (`apps::limits::AlwaysOnPlaces`) is counted under the lock of the space, in the transaction of
  the release. So of two publishes at the same time one gets the `403`. A rollback, a restore from
  the trash and a smaller plan are not refused: every admission of an instance asks again who is kept, under
  the same lock. An app without a waiting time goes before one that has it. So an app that comes back from the
  trash has the place again when it is older, or when the other one got the place after a wait and did not
  publish since. The other one then sleeps.
- **The kept place.** The kept app has one of the sandbox places of the space for itself, also while it is down.
  No preview and no other app gets that place. The live version and one old version of the app count as one.
  Each further old version that still runs counts, so fast publishes run at most two versions on that place. In
  a full space the newest version then starts when an old one has ended. A publish
  needs no free place: in a full space the app goes live and starts when another one sleeps. A space
  with a limit of one runs nothing but its always-on app.
- The servers share the slot of a request's start, so two of them make one instance. A process begins at most 5
  starts at a time. A start keeps its turn for 10 s, then it goes on without one, so slow apps of one space
  do not hold up the others. A server that stops begins no start, and waits for the ones that run, also
  after their turn, within its grace time. At most 20 starts go on at a time in a process, with and without a turn, and each
  counts until it ends (a start has a limit of about a minute). While 20 go on, this process begins no start of
  an always-on app. The apps wait in the order in which they came. Visitors still start an app.
- **The order of the locks.** A release that asks for an always-on app takes the lock of the space before it
  locks any row. Each admission of an instance does the same. So nobody waits for the space while he holds a row,
  and no circle can go through that lock. Only the live switch of the app and the migration locks of an
  automatic rollback come earlier, and who holds the lock of the space never waits for these. The release waits
  at most 2 s for the lock, then at most 2 s for each row that it locks before it decides, and then at most 5 s
  for each write. After that the answer is `409 conflict`, reason `space_busy`, with `Retry-After`. Nothing went
  live, and databases that this publish migrated go back as after every failed publish. A person sends the
  same call again. The approval of an agent is used then, as after every release that fails (W3B-D3): the agent
  sends the call without `approval_id`, and a person approves again.
- **A server without the setting** refuses nothing and keeps no place. But its rollback to an always-on version
  takes the same lock and also waits behind the app that has the place. So while the setting changes from server to
  server, a rollback does not take the place of another app.
- **Waits:** a crash loop waits as for requests (10 s, 30 s, 2 min, then 5 min). A start that fails waits the
  same times in its process. An instance that is unhealthy for 5 minutes (at most half the idle time) is
  replaced, with the same waits.
- When the store or the runtime does not answer, nothing changes in that round.
- **A lost node:** its pod counts as running until Kubernetes deletes it (about 5 minutes) and one minute more.
  Then the app starts elsewhere. When many nodes do not answer, Kubernetes deletes later. Then the replacement
  after 5 unhealthy minutes can come first, and the old process can still write until it is cut off or ends.
- **When the setting goes off again**, always-on versions stay live and sleep like the others. A rollback to one
  works. A new publish with `min_instances` above 0 is refused.
- **Limits:** the waits after a failed start or an unhealthy instance are kept per process and per version, so a
  publish or a restart of the server begins them again. A replacement whose start also fails counts twice. Two publishes that both pass the
  early check are decided at the commit: the migrations of the one that loses have run then.
- **The cost of an admission.** With the setting on, each admission that takes the lock of the space reads the
  plan, the always-on apps and their old versions under it. With it off, it reads none of these. Measured on the
  build server on 2027-01-01 (test build, database on the same machine, 1000 calls for each row, an app has 20
  older versions; `postgres_measures_an_admission`), the whole call, p50 / p95:

  | Apps in the space | Apps that ask | Setting off | Setting on |
  |---|---|---|---|
  | 1 | 1 | 4.0 / 5.7 ms | 5.4 / 7.3 ms |
  | 10 | 1 | 3.9 / 5.2 ms | 5.3 / 7.3 ms |
  | 200 | 1 | 4.0 / 5.5 ms | 5.3 / 7.2 ms |
  | 10 | 10 | 4.1 / 5.6 ms | 5.5 / 7.5 ms |
  | 200 | 200 | 4.1 / 5.4 ms | 12.1 / 15.1 ms |

  The last two rows need a rollback of each app to an always-on version. A request to an instance whose time
  still runs takes no lock and makes none of these reads.
- **The cost:** the log line `an always-on app started` names each start and wake. A summary comes every hour.
- **Staging check, before the setting goes on in production.** A person starts it:
  `deploy/staging/tool.sh bash deploy/staging/ops/always-on-check.sh --app <uuid> --host <host>`. It only looks.
  With `--move <node>` it takes the app away from its node and waits until it is back on another one. It lists
  what moves and what stays, and it stops at a node with a database until the person says to go on. The
  head of the script says how to test a lost server without harm to the live data. The setting must be on in every
  server, because the limit and the kept place hold only in a server that has it.

For the owner (provisional):

- The limit: 1 always-on app per space, on the Team plan only (`limits::ALWAYS_ON_APPS`).
- The price: an always-on app runs all 730 hours of a month and has no price of its own yet.

**Two versions of an app at a release.** Postgres keeps one password per role. So each password belongs
to a deployment, and a binding has a second role that is made when a new version starts while the
password of the old one still works. The start of the new version leaves the old one its password; when
the new version is live and has its own, the old one's works for 30 minutes at most, and the repair ends
the sessions that remain. A third version takes the role of the oldest password, whose sessions end
first. A start asks again whether its version is the live one, and whether no other server took the
start over, while no other password of the binding can be issued. So a late start takes nothing. Both
roles have the same rights and end together with the binding: the second one inherits from the first
one, so a right or a row policy that the owner of the database gave to the name of the first one holds
for both. One that names the second does not hold for the first, and `current_user` differs. The second
role is not counted in the connection budget: for the time of a release a binding can hold twice its
connection limit. A server of the release before knows none of this: during the rolling deploy that
brings it, a start by an old server still sets the password of the first role, and an old server still
wakes an old instance. A rollback to that release has the same problem, and its end of a binding leaves
one of the two roles. So this goes live before the first app with a database does, and no rollback goes
behind it after that.

**Automatic rollback as built (W-3c, run 31; W-3d, run 54; W-3s and W-3e, run 59)**: a forward publish of an app that already had a
live deployment records a watch (`app_rollback_watches`, migration 0040) for the 15 minutes after
it; first publishes and rollbacks are never watched, so rollbacks cannot ping-pong. A watcher in
`ruum-server` (`apps/rollback.rs`, every 15 s, one claim per watch across replicas with a claim
token that every write of the tick must hold) reads three server-side signals: the gateway's
`5xx` answers, counted **per visitor** in `app_gateway_metrics` (reported by `ruum-gateway` on its
internal route; a visitor is a person the workspace admitted, a partner key, an agent or another app, and all anonymous
visitors and signed-in outsiders together are one visitor; a request with a body never counts a
gateway timeout or broken answer; `4xx`, the gateway's own capacity `503`s and browser events
never count), crashes the app caused (an exit with any code or out of memory; never `Killed` or
`TimedOut`; "Restart after an end" says which end is whose) and failed health checks.
The `502` page of an instance that the platform stopped, or could not start, wake or read, is not
counted: the core marks the answer (`platform_fault`, PUBLISH-2). A request that finds no instance
at a remembered address (after its second try, or at once when it has a body) is counted only when the
core still names that address or answers `crashed` or `not_running`. An address from the core that
is malformed is not counted, and neither is a failure that the core gives no answer about. The `5xx` rule needs at least 5 *people* who got a `5xx` of the app itself,
a share of visitors above 1 % and at least `error_rate_factor` times the share of the hour before, and at least 5 people in one slot of one gateway in that hour (see below); the visitors
of a window are the largest count of one gateway's slot, so replicas do not lower the floor. A crash
or an `Unhealthy` reading releases nothing (see "Where it goes back to" below). When a migration
was applied after the target went live, the watcher never switches back: it marks the watch
`migration_blocked` and opens an issue. Otherwise it publishes the target under the app's live
switch as the app (actor `{kind: app}`), writes
`app.rolled_back`, stops the broken instance and opens an issue. The release runs as a task of its
own that renews its hold every 5 minutes, has a time limit of 15 minutes up to its final write
(`AUTO_RELEASE_TIMEOUT`) and records its own failure; failed tries back off, and no automatic
release starts more than 30 minutes after the end of a watch (`RELEASE_DEADLINE`; the watch is
then given up as `rollback_blocked` with an issue). A change of `auto_rollback` in
`updateAppSettings` waits for a running publish or rollback (the live switch) and answers `409
conflict` with `retry_after` after 30 seconds. Accepted limits and numbers: backlog W3C-D1,
W3C-D2, P-210. The database ends a write that gets no answer (see "Limits of the core pool").

**The start check (card W-3f1, off by default: `RUUM_APP_START_CHECK=on`; `apps/rollback/check.rs`,
`apps/sandboxes/check.rs`).** After a publish that is watched, Ruum tries whether the new live version starts, and
records what it found on the watch (`check_starts`, `check_failures`, `check_result`, `check_at`, migration 0111).
**The record decides nothing**: no rollback, no suggestion, and no answer shows it. The log has one line per check
with the result and a fixed code. Numbers are provisional.

- **No start** for a static app and for an app without bindings (its publish started the image already): `ok`. A live
  instance that runs and stays healthy for 10 s is `ok` too. While a live instance starts, sleeps or is not healthy
  yet, or another start holds the slot, the check waits for the next tick: nothing starts beside it.
- **Else Ruum starts the live instance itself**, 5 s after the publish at the earliest. It claims the shared slot as a
  visitor's request does and **keeps the claim**, renewed while the start runs, until the app was healthy for 10 s.
  Until then visitors get the page "starting"; after it the same instance serves them. On any other result the
  instance is stopped and the slot is free again.
- `failed` is only what the app did: it ended by itself, or its health check fails, while its databases answer.
  Everything else is `unknown`: no free place in the space, a usage cap, a missing image, a runtime or a store that does not
  answer, an instance that the platform ended, live bindings that are not written yet, or no verdict within the health
  timeout of the app plus 70 s.
- At most 6 starts per watch, 30 s apart. The check ends after an `ok` or after two failures in a row. A start is counted
  before it begins. A check that loses the slot or the watch, whose app goes to the trash or gets a newer version, or whose
  server stops, ends without a result and stops its instance. What a server that died leaves is stopped by the next start
  through the slot.
- It needs a sandbox place of the space and no build slot, so a publish is never refused because of it. An app that
  asks for its automatic rollback to be off is not checked.
- **For app authors:** with the setting on, an app with bindings starts once after each publish, also without a
  visitor, and keeps its place until it goes to sleep.

A request that waits for a start held by another process gets "starting" also when that start takes longer than one
minute (before: "not running"). This holds with the setting off too.

**Where it goes back to, and on what evidence (card W-3d, decision 0011-3)**:

- **Only people with an error of the app are proof (card W-3e).** The gateway counts in each slot the people
  (`people`) and the people who got a `5xx` *of the app itself* (`error_people`), apart from its own `502` and
  `504`. Five of them are the floor. Partner keys, agents and other apps are in the share and never in the
  floor, because one person can make any number of them. Ruum also needs 5 people before the publish to compare
  with, and it counts them in **one slot of one gateway** (15 minutes) of the hour before. Four people in one slot and four
  others in the next are not enough: a sum would count one person several times. Without them there is no
  rollback, only a suggestion, and the issue says what Ruum saw, not how many people there were. An older gateway sends neither number, so its counts never start a rollback.
  Update the gateways too; until then, and in the first hour after it, Ruum can mostly only suggest. While servers of the
  release before still run, one of them can take a release with a suggestion as proven and go back to it later.
- **A hint leads to a suggestion, not to a rollback (cards W-3s and W-3e).** The same rise for 5 named visitors of
  any kind, with any server error, or without enough people before: Ruum marks the watch (`suggested_at`), writes
  `app.rollback_suggested` and opens an issue, once per watch. `App.release_watch` shows it to people with
  `edit`. The release stays live and the watch goes on, so a proof that comes later still takes it back, and then
  both issues exist. The window ends as `rollback_blocked` with the reason `suggested`, and such a
  release proves nothing. Anonymous visitors alone cause neither.
- **The databases must answer (card W-3e).** Right before the release Ruum reads once from every database that the
  app is bound to, a small read, at most 10 seconds for all. No answer is the platform's fault, so the try fails and comes again.
- **A binding to another app is checked as the person who gave it (T-771)**, because the app itself mostly cannot
  see the other one: a binding to an API (`http` or `events`) stays when that person is in the space now, sees the
  other app and may give the API now, as at a publish. For a binding that an agent gave, this is the agent's
  person, also when the agent is gone or has a smaller scope now. Else the watch ends `rollback_blocked`. The issue has one
  text for every reason and names neither the binding nor the other app.
  **Two limits, in which the broken version stays live** (backlog AB-1): a binding that stays at a publish keeps its
  first giver, so when that person left, a later publisher who may give it does not help; and a binding that an automatic
  rollback made new (with fewer scopes) has the app as its giver, so the next automatic rollback is refused.
- **One visitor's crash never takes an app back.** A release that is down at the end of its window stays live as `rollback_blocked` with the
  reason `failed_check`, and an issue says so. Down means: at the last reading its live instance crashed
  or is unhealthy, or nothing runs since a crash. A crash whose instance was replaced is only counted, and
  the release passes as `clean`; otherwise one crash anywhere in the window would keep the release unproven.
  A crash shortly before the end can still do that, on the safe side: live, unproven, with an issue. The
  cost: a release that crashes now and then, but runs at the last reading, counts as proven. The start check
  (below) only records whether a version starts; the rollback that uses its record is not built (card W-3f2, backlog T-457).
- **The target is the newest proven release** before the live one that was live in the 24 hours before the
  publish, not simply the one before. A release is proven when its watch passed with the setting on
  (`reason` = `clean`), or when it has no watch (a first publish or a rollback) and was live for 24 hours.
  Both limits leave 45 minutes for clocks that differ. A rollback does not take over the proof of the
  release that it copies, because a person can go back across a migration: Ruum goes on to that release and
  compares the schema since then. The issue names the releases that are skipped. Without a target the watch
  ends `rollback_blocked` (`no_proven_release`). A server of the release before writes no reason, so its
  passes prove nothing: after the update an app needs one more good publish.
- **Every change of the schema counts**, also a migration that somebody ran directly, one with an unknown
  outcome, and an in-place restore. Ruum reads them under the migration locks of all databases that the
  app is bound to now, and holds the locks until the switch is written. A lock that is busy for 2 seconds
  is a failed try. The order of the locks is in the module docs of `apps/rollback.rs`.
- **The order of changes comes from the journal**, which is kept for 90 days (`ruum_core::retention`). A
  migration that the journal gave up is older than a release that it still has. When it gave up the
  release too, the times decide: more than a day before the release is older. A migration within that day
  that is not one of the release's own blocks the rollback, and the issue says that Ruum cannot tell
  which came first. A database that the app got after the release was live, and that the release
  would now get under the name of its binding, blocks too: the release never ran on it.
  Two bindings that swapped their databases block as well.
- **A pod that Kubernetes removed is no crash (card W-3p)**: a delete, a drain, an eviction or a preemption
  reads as `Killed` with any exit code. Out of memory stays a crash of the app, and so does an end
  before the delete, unless Kubernetes also marked the pod as disrupted (`DisruptionTarget`).

**The actor of platform actions** (review R14): the automatic rollback, monitoring issues, preview
expiry, scheduled rotation and the regression check have the app as actor (`{kind: app, id: <app
node>}`), `on_behalf_of` null, the reason in `data`.

## Telemetry and privacy (design 9.6)

```
app stdout ──> runtime log shipper (exact-match secret redaction) ─┐
browser script ─> gateway /.ruum/v1/telemetry (session, visit) ────┤
OTel SDK (runtime adds it) ────────────────────────────────────────┼─> processor (ruum-server telemetry)
build and deploy events ───────────────────────────────────────────┘   authenticates the source,
                                                                       overwrites ruum.* attributes,
                                                                       classes from telemetry_fields,
                                                                       secret -> hidden marker,
                                                                       personal -> keyed pseudonym,
                                                                       raw copy (optional, per end user)
                                                                   ──> Collector ──> Loki / Mimir / Tempo
                                                                       (one storage tenant per Ruum tenant)
```

- **Sources are authenticated** (review R5): the processor accepts OTLP from a sandbox only with
  that workload's identity (the workload token or the network identity of the pod or container)
  and **overwrites** `ruum.tenant`, `ruum.app`, `ruum.deployment` and `ruum.environment`; values
  that the app sends are dropped. The storage tenant header (`X-Scope-OrgID`) comes only from
  that identity. Browser batches of an `access: platform` app need an app session.
- **Secrets never reach storage** (review R6): exact-match redaction of the app's current and
  previous secret values and the workload token in the log shipper, build logs and stage
  messages, before the classes, the pseudonym and the raw copy. A platform **deny-list** of field
  names (`authorization`, `cookie`, `set-cookie`, `password`, `token`, `secret`, `api_key` and
  similar) is always `secret`; `telemetry-privacy.yaml` cannot weaken it. An unconfirmed
  suggestion stricter than `personal` (`secret`) applies at once; a confirmation is needed only to
  relax a class.
- **Classes** follow 8.5: `secret` is never recorded (the hidden-value marker); `personal` becomes
  a keyed pseudonym (HMAC with the tenant key, the same `Pseudonymizer` as step 2, so
  `computeAppPseudonym` finds a person's records); `normal` is readable. Unclassified fields count
  as `personal`. Metric labels may only be `normal` (validation of `telemetry-privacy.yaml`, and
  ingestion drops the label). Free text without a template is `personal` and scrubbed with
  patterns only in step 3 (emails, phones, card numbers, IBANs, tokens; no name recognition).
  As built by PRIV-2 (run 42; provisional): the scrubber also reads percent-encoded text (two
  levels, and form encoding), e-mails with letters of any script, Estonian and Lithuanian personal
  codes (date and check digit) and Estonian mobile numbers without `+372` (in two groups, or after
  a word such as `tel`). One person has one stand-in: an e-mail in lower case and NFC, a phone
  number with its country code, an IBAN without spaces, the same in a field, in free text, in
  `computeAppPseudonym` and in a revealed value. That holds for a value of up to 512 bytes after its
  escapes are decoded; a quote before a number hides nothing, except the status of an access log. A browser route that nobody classified keeps only
  segments of a fixed list of common words (`telemetry/browser.rs`); each other segment is a
  stand-in, until a person confirms `url.path` (`normal`: readable after the patterns). Click
  labels and the addresses of failed requests are fields (`label`, `url`, `route`), not text; the
  core makes a field `message` of any other text of a breadcrumb or failed request.
- **The raw copy** (off by default, `raw_copy_days` up to 30; only a person raises it): each end
  user's raw `personal` values are encrypted under a random key per end user, visit and UTC day
  (`telemetry_end_user_day_keys`, migration 0031, wrapped by the tenant key purpose
  `telemetry-raw`, not the pseudonym key; card O-3b). The 0011 table `telemetry_end_user_keys`
  stays unused. The ciphertext is a record attribute in the telemetry store, which every ordinary
  read strips and no filter may name. Expired day keys are deleted (a bounded sweep; a report
  hold keeps them up to 30 days, also when `raw_copy_days` falls to 0); deleting a subject's keys
  shreds them, and a marker (`telemetry_shredded_subjects`) keeps that subject from getting a new
  key in that app (backlog P-179). In step 3 a raw value is decrypted only into an issue, by the
  reporter's own choice (`include`) or answer to a reveal request (`reveal_into_issue`). Capture
  needs a gateway-verified visit (`TelemetryIngest::ingest_visit`); browser batches do not use
  it yet, so no raw copy is written until G-4 wires it (backlog T-168).
- **Erasure** (GDPR, review R13): when a user's account is deleted, or a tenant removes a member,
  a platform job shreds that user's pairwise end-user keys in every app of each tenant. It runs
  per tenant as the system, so no operation reads two tenants. A manager can start it for one end
  user of an app through an ops runbook in step 3 (an additive operation later). Pseudonyms stay
  until `telemetry_days` ends; the privacy notice says so. Error issues (card O-3a) keep no
  pseudonym in the platform database: the user count of an issue is a fixed-size sketch
  (`issues.error_users`, at most 256 63-bit hashes keyed per issue), so a person's hashes differ
  between issues and cannot be looked up; the count is exact up to 256 users and an estimate
  past that. The privacy notice says: "error counts keep an approximate number of affected
  users, not who they are". Built by O-3b: database triggers on
  member removal and account deletion queue `telemetry_erasure_jobs`; the worker in
  `ruum-server` runs each shred in one tenant; the manager's entry is `ruum-server
  telemetry-shred` with the runbook `docs/ops/runbooks/telemetry.delete_end_user.md` (policy action
  `telemetry.delete_end_user`, no API operation).
- **Browser batches** (card G-2): the app includes `<script src="/.ruum/v1/script.js">` itself;
  the gateway does not inject it (backlog P-180: the gateway contract text says it injects, the
  T-6 cases need live HTML byte for byte). The gateway cleans each batch (no query strings, IPs,
  cookies, bodies or form values in privacy mode; long values dropped whole), adds identity only
  from its own state and forwards it to the core's internal route `POST
  /internal/gateway/v1/telemetry` with the browser source credential
  (`RUUM_GATEWAY_TELEMETRY_TOKEN_FILE`). The API process classifies the batch and writes it
  through the Collector, so the API role holds the Collector token too (the processor is no
  longer the only writer). Browser field names never enter the seen-field list (backlog P-182).
- **No cookie without a use (card CONSENT-1; the person's decisions 5 and 7 of 2026-12-22)**: the
  gateway sets no cookie for a page, an app with a server or telemetry. The script links the
  records of one page by a random code in the page's memory; pages of one person are not linked,
  so the user count of an issue counts the **pages** of visitors without sign-in. A page proves its
  traces with a value in `Server-Timing` (`gateway.openapi.yaml`, "Visits"). An anonymous visitor's
  `sub` in `Ruum-User` is new for each request. The full mode starts after the visitor's yes (the
  script's question, or `ruum.recording(yes)` from the app's own dialog); the gateway drops
  full-mode events of a live app without it. The settings show the paragraph for the app's privacy
  notice, and each step that makes an app public waits until the person has it on the screen. The
  gateway cannot check who agreed (the app's code runs in the same page): `agreed` stops a script
  that did not ask, and whoever runs the app answers for a dialog of their own.
  **Roll-out**: gateway pods of the release before still set the old cookie and record in full
  without asking, until the last of them is gone. So before the first public app has real
  visitors, in either mode, every gateway runs this release. The other direction is safe: a new
  pod drops full-mode events of an old script and removes the old cookie. The web UI goes out with
  the gateway: an older report page does not pass the reference to the page on, and the report has
  no records. **Loki too** before the first public app: the settings under "Retention" below,
  because the notice names days.
- **Access**: `edit` on the app; every API answer marks log text as untrusted. Every filter of the
  read operations is escaped into the store's query language by the server, which builds the
  selector (tenant, app, environment); no LogQL, PromQL or TraceQL is passed through.
- **Errors reach agents without being asked** (design 9.6): level 1, the post-deploy check, is the
  stage `check` (card O-4); level 2 (push to the active session) and level 3 (the guardian) need
  agent sessions (step 5). In step 3 the issues and the journal events (`issue.created`,
  `issue.status_changed`) are the hooks that step 5 subscribes to.
- **Forged errors are capped**: browser events never count for the automatic rollback, and new
  fingerprints from browser events are capped (20 per app per hour; then they count under one
  parent issue).
- **Source maps** come in the archive (`telemetry.source_maps`), are stored privately and never
  served; the error pipeline maps frames before storage.
- **Retention** by plan (`AppPlanLimits.telemetry_days`): once a day `telemetry::retention` deletes
  each tenant's log records (backend and browser) one day before they reach the limit, through
  Loki's deletion requests (T-323). The encrypted raw copies are in the log records, so a hold for
  a report ends with them too (`retention::holds_for`: 5 days on Free, 28 on Team). Every read (logs, metrics,
  traces, the values of a report) hides records older than the plan's days, so a record that a store
  still has is not shown. Old metrics and traces are only counted once a day, with the counted window
  in the log line; `RUUM_METRICS_TRACES_RETENTION_DELETE` (off by default) asks the store to delete
  them, which Mimir and Tempo cannot do for one tenant (T-512): there they end with the stores' own
  retention for all tenants, which must not be longer than the longest plan. **Loki needs these settings** (only
  `deploy/dev/telemetry/loki.yaml` has them today): `retention_enabled: true` and a
  `delete_request_store` in the compactor, or each deletion request fails and only a warning in the
  log says so; a `delete_request_cancel_period` of minutes (`10m`), because the default of 24 hours
  uses up the one day of margin; and a `retention_period` for all tenants that is not shorter than
  the longest plan (30 days), or records go before the plan's days. Before the first public app,
  look at one **physical deletion** in the production Loki: a record that was there, a request, and
  the record gone from the store's chunks (on the laptop nobody saw one in 18 minutes; a query hides
  the record earlier). The storage tenant of a Ruum tenant is
  deleted with the tenant (not built yet, T-453). The audit log, the journal and the query log have times of
  their own (decision 0011-1).

## Issues and reports (design 9.7)

An issue is a typed node of type `issue` (provider `ruum.issue`; decision 0006-6, with the one-line
design text change). Its content (`contracts/manifests/issue.schema.json`) is its versions;
comments are node comments; labels are tags; a board is a smart folder grouped by status. Issues
do not federate in the first version of federation (typed nodes are read-only placeholders there).

- **One concept for problems**: people, agents, monitoring and the report widget make the same
  kind of issue (`source`). The first occurrence of a fingerprint opens an issue
  (`issues_fingerprint_idx`), later ones count. A closed issue whose error returns becomes
  `regressed` (card O-3). A mute always expires (default 7 days, at most 30). Many new
  fingerprints from one publish are grouped under one parent issue (`links.deployment_id`).
- **Reports** (review R1): the consent step runs where app code cannot script it. The widget
  button on the app origin opens the **report page of the platform origin**
  (`https://ruum.space/report`) as a top-level window. The page gets a report session through a
  handoff by the gateway (a one-time code bound to the app, the deployment, the app session or
  the gateway-issued visit, and a state cookie of the page), then reads the preview and sends the
  choices to `/.ruum-report/v1/` with a CSRF token that the app origin never sees. The report is
  about the page whose button was pressed: the window carries a sealed reference to it (5 minutes,
  `reports::page_ref`), and no cookie is set. The gateway keeps a map from a page to the traces it proved; records are attached
  only through that map, never through a `trace_id` that a client only names. It applies the reporter's choices per
  `personal` field (`include` / `pseudonymise` / `remove`), holds the raw copies of the visit
  until the issue closes (at most 30 days), and makes the issue from the app's bug template.
  Non-members get a receipt token (`/r#<token>` on the platform origin, at least 128 random bits;
  `resolveIssueReceipt`, `decideIssueReveal`; the actor of a decision is `issue_receipt`). Public
  apps rate-limit reports per visitor and app. `reporter_email` and the values that
  the reporter shared are deleted 30 days after the issue closes (the person's decision 6 of
  2026-12-22).
- **Receipts as built (X-2, run 26)**: receipt tokens are stored as hashes; the public receipt
  paths answer with `Cache-Control: no-store` and are limited to 30 requests a minute per client;
  a receipt lives 90 days (backlog P-186); the system lookup `ruum_issue_receipt_lookup`
  returns only `(tenant_id, issue_node_id)`. The raw copy hold follows the issue's status through
  O-3b's hold (a generation per report) and a sweep every 5 minutes over the reports of the last
  31 days. A trashed open report issue keeps its hold until it is purged or the 30 days end, and
  its receipt answers `404` meanwhile (backlog T-186). A reporter decision applies only when no
  other decision came in since the receipt was read (`409 decision_changed`). The reveal e-mail
  names the app and labels the reason as untrusted text, never a value or the token; it goes
  through the mail outbox (English only, like the other platform mails). Revealed values and
  `reporter_email` are not yet touched by the telemetry erasure (backlog P-187).
- **Errors into issues as built (O-3a, run 27)**: a fingerprint (v1) is a BLAKE3 hash over the
  error type (hashed as its pseudonym, so confirming the type field keeps the group), a
  normalised message template and the first three in-app frames after source mapping. A group
  becomes a `monitoring` issue from the gallery's error template, actor the app, in the `Issues`
  folder next to the app (else the app's folder). Counts and the user count are provider state,
  not versions; the user count is a fixed-size sketch (`issues.error_users`, see "Erasure"),
  exact up to 256 users. A closed issue whose error comes back after `closed_at` becomes
  `regressed`; muted issues keep counting. Browser errors: at most 20 new fingerprints per app
  per UTC hour, more count under the hourly parent "Additional browser errors this hour". After a
  publish, the 6th new fingerprint in 10 minutes opens the parent "New errors after publish"
  (`links.deployment_id`). One batch files at most 32 new groups and routes at most 256 distinct
  fingerprints; the rest count under the hourly "More new errors this hour" parent. Previews map
  frames but file no issue. Source maps (v3 only, no `sourcesContent`, no fetches, at most 2 MiB
  and 64,000 segments per deployment) are read from the private archive; node22 drops maps from
  the build input and output. A record whose declared maps were not read counts only under an
  existing group, else it is stored with `ruum.issue.unmapped` and no issue. Admission: a lock
  per (tenant, app) and a share of 2 of the 8 lock-pool connections per tenant, only for a
  fingerprint without a group, at most 10 s; then the batch is stored, and its new errors carry
  `ruum.issue.unmapped`: the app's log (`searchAppLogs`) shows them, and the next batch with the same
  error makes the issue (backlog T-202). Counting is best effort:
  a worker per tenant coalesces counts for up to 1 s, one transaction per group per flush; a
  stored batch never fails for its counts. The ingest takes room for the charge and queue space, routes, meters, then
  stores logs, metrics and traces in this order: a batch that is refused before the metering is not
  charged, one that is cancelled during the routing is; what a store refuses after it is charged (P-98).
  The routing refuses a batch only before its first write. When it fails after it tried to make,
  reopen or move an issue, the batch is stored and charged once, and the sender sees a success.
  Its errors that were not routed yet, also those of an issue that exists already, carry
  `ruum.issue.unmapped`, and no issue counts them (T-589). `listIssueEvents` reads the classified store only (masked like
  `searchAppLogs`); the browser family comes only from the gateway's envelope field (Chrome,
  Firefox, Safari, Edge). Migrations 0035 and 0036 (the index `CONCURRENTLY`).
- **Reports as built (G-4, run 29; provisional)**: the gateway serves the handoff
  (`/.ruum-report/v1/` and the `/report/callback` code on the report origin,
  `RUUM_GATEWAY_REPORT_ORIGIN`, default the platform URL), `createReportSession`,
  `previewAppReport` and `createAppReport`; the core calls use the credential of
  `RUUM_GATEWAY_TELEMETRY_TOKEN_FILE` and fail closed (`503`) without it. Limits (chosen from
  measurements by card REPORT-LIM, provisional until the person confirms them, backlog T-232):
  per visitor (30 handoffs, 10 reports an hour), per app (600 handoffs, 100 reports an hour) and
  per workspace (3000 handoffs, 500 reports an hour); the app and workspace buckets are checked
  first and a refused request counts nowhere; a new anonymous visit gets no bucket of its own; a
  signed-in visitor's bucket follows the pairwise subject. An anonymous visitor also counts by
  its client address (60 handoffs and 20 reports an hour per IPv4 address or IPv6 /64, 120 and
  40 per IPv6 /48; the peer, or the last `X-Forwarded-For` address of a local proxy), so a fresh
  page gives no fresh allowance (T-233); the store keeps a keyed hash of the address,
  never the address. Codes and report sessions have a share per workspace (1,000 of 20,000, so
  20 workspaces must hold their whole share to fill a map); a full map lets go only the
  requester's own oldest entry, or refuses only the requester (`429`), never another workspace's
  entry (T-234). A replica runs one admission of a workspace at a time (another waits at most
  1 s, then `503`), and at most three admissions of all workspaces at once, in one
  first-come queue: a flood of refused requests of one workspace holds at most one of the
  report pool's four connections, many flooded workspaces at most three. A local proxy without a
  usable `X-Forwarded-For` makes the gateway log "a report request came from a local proxy
  without a usable X-Forwarded-For" (at most once a minute): then all anonymous clients share
  one address bucket. A non-empty `screenshot` or `drawing` answers `422` until a card stores them (P-201). A reporter who cannot see the issue
  (`view` on the app's issues folder) gets a receipt token and no issue ID. A signed-in outsider
  may report on a public, live and approved app (with the pairwise subject). A report takes only
  its own session's traces and records, and holds only the reporter's own raw-copy keys of the
  visit; a release also ends the report's older holds on other people's keys. A raw copy erased
  between the check and the reveal files the report without values. The issue keeps the visit,
  the record count, the locators and the choices; the records stay in the telemetry store under
  normal retention (no stored snapshot; P-202). Signed-in browser batches keep a raw copy (T-168),
  and the erasure job marks every app of the tenant (T-183). The issue's `links.error_reference`
  carries the ERR-1 reference (additive). Not built: the error-group link (T-235). The report
  and receipt pages and the `/.ruum-report/` route came with U-4b (run 30, below).
- **What a report holds (PRIV-2, run 42; provisional)**: "Remove" keeps nothing of the field in
  the report: its locator is dropped, nobody can ask for it later, and a record without a field
  that can still be revealed holds no raw copy. All fields of a person, visit and day have one
  key, so a report with a removed field places no hold on it: the other fields can be allowed only
  while the copies live anyway (`raw_copy_days`), also after a reopen. The app's own logs do not change (they cannot
  delete one entry), and the report page says so. Free text, exception messages, stacks and
  addresses with a stand-in count as `personal` fields of a preview; the preview has the template
  and stored text only of records that the reporter's own browser sent. The page sends the IDs of
  the preview's records (`records`). A record with `personal` fields that is not among them is not
  attached, a value that the preview did not show is not revealed, and without the list no value
  is. The stand-in of a revealed value is made with the key of the source that wrote the record,
  so a preview's report never shows a live stand-in.
- **Report pages as built (U-4b, run 30; provisional)**: `/report` and `/report/callback` (one
  route) start the handoff, redeem the code and show three steps (what happened, what Ruum
  attaches, send). `?app_origin=` is the only query parameter read: it must be a bare origin
  (no path, query, fragment or credentials), https on https pages, not the platform origin, no IP
  literal, never a `content` host of the apps domain; a `*.ruumapps.net` or
  `*.ruumapps.localhost` host starts the handoff at once, any other host after a click. The state
  cookie is `__Host-ruum_report_state` (`Secure`, `SameSite=Strict`, 120 s, 256 random bits). The
  callback removes `code` and `state` from the address at once (replace, no history entry), and
  every page and fetch sends `no-referrer`. Records are sent only after the reporter has seen the
  preview (fail closed when the preview fails; "Remove records" sends the report without them).
  Choices are explicit per shown field (default `pseudonymise`, `include` only where the preview
  has the reporter's raw value), never `"*"` (a field named `*` is neither shown nor sent). Details
  are only the browser family and window size that the page measures (one removable item; no
  route, version or error reference from the address, T-244); the error reference is a manual
  field. Screenshots and drawings are not offered (P-201). Both receipt shapes: an issue ID
  ("Open issue" to `/issues/:id`, which finds the member's workspace that has the issue) or the
  receipt link `/r#<token>`, shown once. `/r#<token>` reads the token from the fragment, removes
  it from the address and the history at once (a reload of a bare `/r` shows "This link doesn't
  work"), sends it only in POST bodies with no cookies, tenant or CSRF header, shows the status,
  the open reveal requests (Allow / Don't allow per field, "allow after all" while the raw copy is
  held) and the `409` hints of X-2; a new token in the same tab mounts a new view, so late answers
  for the old token are dropped. The issue page shows `report.revealed` values to people with
  `edit` and offers them "Ask to see more" (`createIssueRevealRequest`) while the raw copy is held
  (P-206). Caddy routes `/.ruum-report/*` of the platform origin to the gateway on the laptop
  stack (`RUUM_GATEWAY_UPSTREAM`, host port 8494) and on staging (only when apps are on), and
  sets `Referrer-Policy: no-referrer` and `frame-ancestors 'none'` on `/report`, `/report/*` and
  `/r`; the Vite dev and preview servers do the same (`web/report-headers.ts`). The report widget
  stays off (`reports.widgetEnabled: false`, `RUUM_GATEWAY_REPORTS_WIDGET_ENABLED` default off;
  P-204) until the rest of T-235 is done (the error-group link); T-241 and T-242 are done (run
  38), the visit map is shared (T-325, run 39) and the replica check runs in `status.sh
  --checks` (T-326, passed at run 39's release).
- **Reports across gateway replicas (GW-SHARED, run 38; provisional, P-232)**: the handoff
  codes (60 s), the report sessions (15 min) and the report limit windows live in the platform's
  Postgres (migration 0045, tables `gateway_report_pending` and `gateway_report_windows`), which
  every gateway replica reaches through `SECURITY DEFINER` functions `ruum_gateway_report_*`;
  the role `ruum_gateway` still reads and writes no table. Keys are BLAKE3 hashes of the code or
  the cookie; the payload is sealed (AES-256-GCM, a key derived from the user-token seed, bound
  to kind, key and tenant). Each map is bounded in all and per tenant; a full map lets go only
  the requesting tenant's own oldest entry or window, or refuses that tenant (`429` for a
  window) when it holds none (T-234 now also for windows). A session is claimed while its report
  is filed, so it files once on any replica. The store has its own pool (4 connections, 2 s
  waits; the functions that take the advisory locks set `lock_timeout` 2 s); a stuck store gives
  `503` on report paths and never slows the host lookups. The handoff needs
  `Sec-Fetch-Dest: document` as well as `Sec-Fetch-Mode: navigate`. `MemoryReportStore` keeps
  the same rules for tests and a gateway without a database.
- **The visit map across gateway replicas (REPORT-5, run 39; provisional, P-236)**: a replica
  keeps its own visit map and, only for an app with reports on (the server switch and the app's
  `report_widget.enabled`, `telemetry::reports_on`, the same predicate as the widget), puts new
  traces and raw-copy locators in a bounded outbox (8,192 entries, 1,024 per tenant; full means
  dropped and counted) that a flusher writes every second into `gateway_visit_entries`
  (migration 0046, forced RLS) through three `SECURITY DEFINER` functions
  `ruum_gateway_visit_put`, `_get`, `_sweep`. The row key is a keyed hash of the hash of the page's
  code; the payload is sealed (AES-256-GCM, its own key derived from the user-token seed, bound
  to kind, row key and tenant). Bounds: 64 traces and 256 locators a visit, rows live at most
  1 h, 100,000 rows in all, 12,500 a tenant; a tenant at its share or in a full table lets go
  only its own oldest row, and a tenant with none stores nothing (fewer records, never another
  visit's). The put refuses any isolation level but read committed. A report merges the shared
  entries of its visit with the replica's own map (same site and session filters, newest 64 /
  256); a store error falls back to the own map. **One page keeps a trace on all replicas**
  (CONSENT-1, migration 0073): before the flusher writes a trace, it claims the trace with
  `ruum_gateway_trace_claim` (`gateway_trace_owners`: keyed hashes of the trace and the page, until
  5 minutes after the end of the trace's proof; at most 200,000 claims, 12,500 a tenant). A report
  uses only claimed traces, so a trace without an answer is left out. The first flush decides
  (about a second), not the first request. A tenant at its share lets go the claim that ends first
  and takes none that ends then or before, so nobody claims again what it let go. A shared trace of a gateway without the claims is left out. The visit store has a pool of its own (one
  connection, a 1 s wait; the integration's fix of Kimi's final re-check of run 39), so its
  flushes, sweeps and reads never take the report state's four connections; a gateway pod
  opens at most 13 connections (8 + 4 + 1). Still per replica: the trace check of the
  telemetry route (`verified_trace_id`, T-341).
- **Atomic report filing (REPORT-4, run 38; provisional, P-233)**: `file_report` picks the issue
  ID first, holds the raw copy, writes the issue and then its `issue_reports` row; on a failure
  it removes the issue again (`NodeStore::discard_created`: only a typed node of the tenant that
  the app made, nobody else touched and that has no children) and releases the hold. A row is
  written only for a live issue younger than 5 minutes; the report sweep removes `report` issues
  without a row after 15 minutes when nobody else touched them. `links` keys of a later release
  are kept through every rewrite (at most 16 snake_case keys, 4 KiB; `issue.schema.json` allows
  them, T-239). The e2e stack runs a real gateway, and `web/e2e/reportGateway.e2e.ts` walks the
  real handoff (T-241); `deploy/staging/ops/report-headers-check.sh` checks the live report
  headers in `status.sh --checks` (T-242).
- **Revealed values and agents** (review S2): a reporter's `include` or reveal shows the value to
  people with `edit`; agents that work on the issue see the pseudonym, unless the consent text
  says otherwise.
- **Report attachments stay private** (review R12): screenshots, attached visit records, the
  choices and revealed raw values are never copied by `copyNode`, never put in a template (also
  for issues in `include`) and never published (`updateProjectPublication`).
- **Fix in a session** (a button that opens an agent session) is step 5; step 3 keeps
  `links.session_ids` in the content for it.

## Templates (design 2.7)

- A template is a folder of type `template` with `template.yaml`. Kinds: `project` and `issue`.
- **The gallery** is bundled with the platform (`gallery:<slug>`, versioned with the release),
  never a node of another tenant, so no operation reads two tenants. It is loaded at start from a
  configured directory (default: the bundled `gallery/`) through a small `TemplateSource`, so a
  self-hoster can add templates. The first gallery: `web app + Postgres + sign-in`, `static
  site`, `internal tool` (read-only file views in step 3), and the issue templates `bug`,
  `feature`, `question`, `error` (the template of monitoring issues). Gallery templates vendor
  the SDK in the archive, start `app.yaml` with `# yaml-language-server: $schema=<stable URL of
  app.schema.json>`, and ship an `AGENTS.md` (structured logging, parameterised SQL,
  `telemetry-privacy.yaml`, the `-- ruum:classes` header).
- **Setup** (`instantiateTemplate`): folders, databases (manifest, migrations, masked sample data),
  the app from its archive with the first preview, issue templates, role placeholders. Step 4
  replaces the archive with a repo scaffold. "Update from the template" needs step 4's merge
  plugins: backlog.
- `createTemplate` follows the copy rules of typed nodes: databases as masked sample data (never
  `full`), apps without secrets; sessions, agent memory, logs and report data are never in a
  template.

## Public projects (design 9.9)

**V-1a first** (decision 0009-10, 2026-12-06; card V-1a, built in run 27): before restricted
folders, only items **without children** can be published: an app node, and a database node
through its public schema. A folder, issues, a repo, a file or any node that has or can have
children is refused (`422 validation_failed`, hint `item_not_publishable`). The grant stays per
item, so no node added later inherits it. The rest of this section (issues, the full checklist)
is built **after restricted folders** (design 16, decision 8):
`updateProjectPublication` writes `viewer@anonymous:*` or `viewer@user:*` on each chosen item,
never on the folder. A database item needs a public schema; `personal` columns are the hidden
marker for the public (no pseudonyms: outsiders could link records); public queries have a short
timeout, a row cap, a rate limit per visitor and caching. Issues are published without report
attachments. Anonymous callers read a public database through a separate additive operation,
`queryPublicDatabase` (card V-1b), not through `queryDatabase`. Remix stays in the backlog.

**V-1a as built (run 27)** and **V-1b (public databases, T-195)**: V-1a shipped app items
(`viewer@anonymous:*` or `viewer@user:*`). A published app is raised to
`access: public` (audience `public`) and lowered back only when its recorded previous access was
lower; a cleanup (unpublish, move out, trash) only ever lowers access, never raises it. A revoked
public-apps approval closes every open publication of the tenant in the same transaction (system
actor) and stays closed after a re-approval; the gateway admits a `signed_in` session through a
stale `user:*` tuple only while a `signed_in` publication lists the app and the approval is on
(otherwise only members). Public visitors who are not members (anonymous visitors and signed-in
outsiders) get the app's explicit `public_role` when `access: public` and the role is active in
the live manifest, or no role (empty `roles`, fail closed; decision 0010, card PUBROLE-1); never
the app's `default` role. A `signed_in` publication never sets `access: public`, so its signed-in
outsiders get no app role. Members keep their normal roles. The feed
gives `gained` and `lost` markers for app publication changes (not databases, which never grant
`view`; since PRIV-1 `gained` only to callers with a right of their own).
**A `signed_in` publication gives `use`, never `view` (card PRIV-1, finding PV-1)**: every "may the
caller see this node" of the core goes through `authz::own_view`, which does not count
`viewer@user:*`, so a guest without a share gets `404` on the app, its grants and its role grants and
no entry of it in the feed. This is the expand step for the relation `node#public_user` (in
`schema.zed` and in `use`, not written yet). Release order: (1) this one reads it; (2) the next one
writes `public_user` instead of `viewer@user:*`, deletes both on a removal, and a migration puts the
move of each open `signed_in` publication into `authz_outbox`; (3) a later one moves what release 1
wrote during the rollout of release 2, then drops `user:*` from `viewer`, and `own_view` becomes
`view`. Never write the tuple earlier: a server writes its schema at start, and SpiceDB refuses a
schema without a relation that still has tuples, so a rollback could not start.
The permission `node#view_above` (every way to `view` but the node's own `viewer` relation) serves
`own_view` until step 3; it has no tuples, so a rollback is not affected. While both releases run, an old
server that restarts writes a schema without it, and list and node reads of the new servers fail
(closed) on published apps until a new server starts. `own_view` makes a bounded number of calls, whatever the
number of nodes or grants.
In `listGrants`, `updateGrant`, `listAppRoleGrants`, `listAgentActivity` and the feed, the address of a pending email
grantee shows only to those who see the email of a user grantee (a member who may share the node; for
role grants, who may change them); others get `{ "type": "email" }`. `project.publication_changed` was written in the release that adds it, without the
read-only release of design 12.7 (backlog P-190). Migration 0039 (`project_publications` app
access record). V-1b adds `database` items (live non-branch databases with a non-empty
`public_schema` of existing tables or views) using the non-inheriting `public_schema_reader`
relation (`read_public_schema`, never part of `view`, `query_read` or `parent->view`, so branches
never inherit access and tenant guests gain no `Role::View`) and the additive read-only endpoint
`queryPublicDatabase` (`POST /v1/public/tenants/{tenant_id}/databases/{node_id}/query`) with
personal/secret columns always shown as hidden markers, non-public tables/catalogs refused, short
timeout (2 s), row cap (100), per-visitor and per-database rate limits, and a short cache (5 s).
Card PUBQ-2 (run 32, migration 0041) hardens it: a `sqlparser` AST check with real scopes on both
dialects replaces the token heuristic (fail closed: every AST form not allowed is refused, and so
is every call written without parentheses except the date and time keywords); the limits are
one-minute windows in `public_query_limits` (forced row-level security, visitor keys as keyed
BLAKE3 digests of the tenant and the visitor, never a raw address or user ID), shared by every
server, with a per-process pre-check before the publication lookup; every core-database read of
the public path (also the optional sign-in) runs with a 2 s `statement_timeout` and a 1 s
`lock_timeout` (`504 statement_timeout`); the cache stays per process.

Card CORE-3 (T-258) closes the two gaps that were left. **Functions**: a public statement calls
only the functions on the list of its engine (`databases/query/public_functions.rs`; before, a
deny-list); a quoted name, a function whose name is not listed (of an extension or of the tenant), a function that returns
rows, the one-call memory amplifiers (`repeat`, `lpad`, `format`) and the aggregates whose value
grows with the table (`string_agg`, `json_agg`) are `422 statement_not_allowed`. The list is about
what the visitor writes: a published view runs what its owner wrote in it. It compares names only: a
function of the tenant with a listed name passes it, and the engine's own rules decide (on Postgres,
the functions that a masked session may run). **Row order**: an index that holds a hidden column gives rows in the order
of the hidden values, also when the statement never names the column. When the database has a
hidden column, the engine runs a public statement with the index-ordered scans off
(`DatabaseEngine::execute_without_index_order`; `enable_indexscan` and `enable_indexonlyscan` off
for the transaction), so rows come in the order of the table or of the statement's own `order by`,
and a condition still uses its index through a bitmap scan. The cost: a top-N query sorts its
rows, inside the 2 s limit. The key of the short answer cache has the classes of every table of the
database, so a cached answer ends at once when any column becomes hidden, also a column of an
unlisted table behind a listed view. **Not covered**: an order that the owner of the data stored in it
(backlog T-479).

Card SQL-SAFE (run 43) bounds what one statement costs before it runs. **The parser**: `sqlparser`
0.63 reads the text in `IN (...)` and `POSITION (...)` twice when the first attempt fails, so nested
levels double the work, on a thread that nothing can stop. Every parse of a tenant's SQL (the public
path, `queryDatabase`, the migration requests) first counts the reads in the worst case on the
tokens, and refuses a statement over 500,000 reads (a longer text: 8 per token; both numbers are
provisional) with `422 statement_not_allowed`. Check the speculative parses again at every update of `sqlparser`.
**Types**: on Postgres a public statement casts only to a short list of common types, because every
relation has a row type of its name, and a cast to it showed the columns of a table that is not
published. The limit of one large cell and the classes of children and partitions are in STEP2
("The engine security model", 9).

## Apps calling apps (design 9.10)

- **API bindings** (`bindings.<name>.api` + `scopes`) give the calling app's principal
  `app_api_scope:<called>/<api>/<scope>#consumer`. The deployer must have `grant` on each scope
  (`manage` on the called app, or the app role named in `granted_by`). A preview gets only the
  scopes that the called API lists in `preview_scopes`.
- **Internal** calls go to `http://<binding>.<api>.ruum.internal` through the internal gateway,
  which authenticates the caller by its workload token and network identity (the caller network
  gate, below), removes
  `Authorization`, and adds `Ruum-User` with `actor: app`, the scopes, and for a delegated call
  `on_behalf_of` and the `chain` (at most 3 hops). A sandbox never reaches another sandbox
  directly: the network policy lets it reach only the runtime API (and the egress proxy), and the
  runtime API's binding check is the boundary between apps (RT-DEPLOY, run 34: staging runs
  Flannel with kube-network-policies, not Cilium, and a per-binding network rule cannot express
  "this caller to that app" because the runtime API makes every connection).
- **External** APIs are published through the app gateway for users with app roles, partners
  with API keys (`createAppApiKey`, at least 128 random bits, a gitleaks rule for
  `ruum_appkey_`), or the public (with platform approval). Agents use external APIs of live apps
  only when live use by agents arrives (S1).
- **Partner keys as built (B-3a, run 26)**: a key is `ruum_appkey_` and 52 base32 characters (256
  random bits), stored as a SHA-256 hash with an 18-character display prefix; users with `manage`
  create keys for a live `external` + `http` API that lists `partners` in its audience; scopes a
  subset of the API's, 1 to 6000 requests a minute (default 60), expiry 1 to 365 days (default
  90). An app has at most 50 keys that work (provisional); one with more keeps them, and
  a new key gets `403 quota_exceeded`. The gateway checks a key only on live apps that run a server (a static site or a preview
  answers `403`), only on the app's apps-domain host (never on a custom domain until W-5 adds its
  own test), refuses a malformed key before any lookup, and answers one `401` for unknown, other
  tenant, other app, revoked and expired keys. It strips `Authorization` and sends `Ruum-User`
  with `actor: partner`, `sub: partner:<key-id>`, `api` and `scopes`, no roles. Rate limits are
  per gateway process. **A revoked key stops within about a second**: the
  gateway follows the core's feed of changes (card GW-FEED, `ruum_core::gateway_invalidations`,
  migration 0098). Without the feed it stops within the 3-second answer cache plus one request. Events (R-6) are still refused in a node22 manifest.
- **API bindings as built (B-3b with G-3, run 32)**: `internal` and `external` `http` APIs bind
  (`events` only with the switch of events, card R-6b2). The internal gateway (`ruum-runtime-api`) answers
  `<binding>.<api>.ruum.internal` (the drivers write these names into the sandbox's
  `/etc/hosts`); the core checks the active row, the called app's live manifest (a preview:
  its live `preview_scopes`), `app_api_scope#call`, the delegation (user `use` on the called
  app; a delegation with an agent is refused; at most 3 hops), counts the caller's checks
  (1200 a minute per calling principal and core process, provisional; `429` with
  `Retry-After`), meters and records the call in the called app's telemetry (no record, no
  call), and signs the `Ruum-User` (`RUUM_APP_USER_TOKEN_KEY_FILE`: the gateway's user-token
  key; the runtime API holds no private key). External APIs take a 60-second `app_binding`
  token from `issueBindingToken`, checked uncached at the app gateway on live apps-domain hosts.
  Staging wiring (the keys, DNS, the network path) is built by RT-DEPLOY (run 34, below). Not
  built: WebSockets and streaming through the internal gateway, retries and circuit breaking,
  calls between tenants.
- **Internal gateway follow-ups as built (G-3c, run 33; the safe subset of backlog T-255)**: one
  total deadline per call (30 s, at most 30 s since G-3d; at most 60 s before) covers the request, the answer's head and its
  whole body; the answer is read whole and may be at most 10 MiB. Over the cap the caller gets
  `502 unavailable` with hint `response_too_large`, past the deadline `504 unavailable` with hint
  `upstream_timeout` (no new error code), and the called app's connection is closed. Request and
  answer bytes count against a held-bytes budget (64 MiB per tenant, 512 MiB in all; over it
  `503` with `Retry-After: 1`). `Set-Cookie`, `Set-Cookie2`, every `ruum-*` and `ruum_*` header and
  hop-by-hop headers of the called app's answer are removed. Every hop is one audit record
  (`app.api_call`: actor the calling app, `on_behalf_of` the user when delegated, target the
  called app, no body, header or token), written before the call: no record, no call. The
  telemetry row can carry the final status: the core's `/call` returns a signed call ticket
  (120 s), and after the answer the runtime API posts `/internal/runtime/v1/call-done`; the core
  claims the ticket once in the shared idempotency store and writes the row from the ticket
  (fail closed: a row that cannot be written gives the caller `503`, never a second row). The
  call runs in its own task, so a caller that disconnects still has its call recorded. This
  status mode was **off by default in run 33** (`Config.call_status_after`, expand then
  contract: mixed core replicas would lose rows); since G-3d (run 34) it is **on by default**
  (below). With it off, the core writes the row before the call without a status, as before. The `app_binding` token has its schema
  (`contracts/apps/binding-token.schema.json`, checked against issued tokens). All limits are
  provisional until measured (P-215). Still open in T-255: WebSockets and streaming, retries and
  circuit breaking, calls between tenants.
- **Internal gateway follow-ups as built (G-3d, run 34; T-264, T-266, T-267 items 1 to 3, T-273
  items 3 and 4, T-274)**: the status mode is on by default; `RUUM_RUNTIME_CALL_STATUS_AFTER`
  (`true` or unset: on; `false`: off, with a warning; any other value stops the start) turns it
  off for a runtime API next to cores older than G-3c. The core keeps the path of an earlier
  runtime API (row before the call). The call ticket outlives every call: the request body read
  is clamped to 10 s (`MAX_CALL_BODY_TIMEOUT`), the total deadline to 30 s
  (`MAX_CALL_DEADLINE`), and the margin counts two `call-done` tries of 5 s, 60 s of clock skew
  between cores (`SKEW_SECONDS`; `exp` has no leeway) and 5 s of slack: 10 + 30 + 75 = 115 s <
  120 s, checked at build time. The ticket stays 120 s, because a core of the earlier release
  refuses `exp - iat > 120`. The ticket claim in the idempotency store is kept 300 s (ticket plus
  three times the skew), not 24 h. A `HEAD` answer keeps the called app's `Content-Length` (one
  plain decimal value, else none). The row says that the call was for a person, never for whom, and
  no read answer shows `ruum.call` or an unknown `ruum.*` field (card PRIV-1, finding PV-7: the
  audit record names the person, so the two would join a name to a pairwise subject); operators
  find the link in the store. The telemetry row of an internal call carries `ruum.call`, the
  ticket's `jti`, which the audit record has as `data.call`. The exchange's `runtime_peer_refused`
  event has the `deployment`, `environment` and `peer` fields; a mutation guards the exchange's
  binding to the caller's own sandbox. `contracts/apps/README.md` says that a `503` after the
  called app acted means the effect is unknown (retry only idempotent calls, or with an
  idempotency key) and that the hints are reason tokens.
- **A called app that sleeps is woken (INT-COLD, run 37)**: the core's `/call` already woke a
  scaled-to-zero app (the same `SandboxDirectory::upstream` as the app gateway, single flight,
  up to 4 s per question) and answered `starting`; the runtime API now holds the call. It asks
  `/call` again after a pause of 100 ms that doubles up to 1 s, and tries a refused connection
  to the woken app again after 10 ms doubling to 250 ms (only a connect error, so nothing was
  sent). One deadline covers it all: the call deadline (30 s) runs from the first question;
  every question after the first is cut at it, and the exchange gets only what is left (the
  ticket math is unchanged). A held call takes a place, at most 16 per tenant and 128 in all
  (provisional, P-229); over the bound it gets the earlier error at once. Past the deadline the
  caller gets `503 unavailable` "the called app is starting" with `Retry-After` (no audit record,
  no row) or, while the app does not listen, `504` with hint `upstream_timeout` (one record, one
  row). The binding check runs at every question, so a revoked binding stops a held call. Only
  the first question counts against the caller's rate (card LIMITS-3, T-312): the core's
  `starting` answer carries a held-call mark (a keyed MAC bound to that check: tenant, caller
  app, principal, deployment, binding and API; valid 35 s from the first check, with 5 s
  allowed for clock skew between replicas), the runtime
  API sends it with the next question of the call, and a question with a valid mark is not
  counted again; any other question counts. Each mark has a nonce and is single use in each
  core process: a `starting` answer to a marked question gives the next mark of the chain (the
  next question number, the same end of life, a nonce derived from the last one with the key),
  at most 40 uncounted questions per counted check (`MAX_HELD_QUESTIONS`). The MAC key is
  derived from the tenant key and the caller app, so every core replica checks the marks of the
  others and gives the same next mark; each replica keeps the nonces it took (at most 65,536,
  fail closed when full), so a chain gives at most 40 uncounted questions per replica. A mark
  used again in the same process, forged, expired or for another call counts. A called app that
  refuses connections now gives `504` after the deadline instead of `502` at once. `contracts/apps/README.md` tells app
  authors to give a bound call a client timeout above 35 s, and that a binding path is relative
  to the app node (the web UI puts it inside the app's folder; an API binding targets the called
  app's node, for example `../../billing/billing`; one `binding_not_allowed` for every cause).
- **Events**: an app publishes declared topics through the runtime API; subscribers get them at
  least once at a path, with retries, a dead-letter queue and replay (from Ruum's own Postgres, decision
  0011-4). **Publishing and delivery are built (cards R-6b3 and R-6c), behind a switch that is off**: with the switch off
  `publishAppEvent` answers `501`. The SDK has `events.publish` and `events.receive` (card R-6f1; section 20 of the same page).
  Ruum's own events for nodes in a binding's scope come the same way. **The contract is there** (card
  R-6a1): `apis.<name>.topics` in `app.yaml` (required for `protocol: events`, which is always
  `internal`), the body `contracts/apps/event.schema.json`, `actor: event` of the user token, and five planned
  operations. Until the later cards: a node22 app with an `events` API or with `events` stays `409
  runtime_not_ready`; the same holds for a static app whose manifest has `topics`, so for each new `events` API (a
  version from before, without topics, stays live, and its publish answers `501`); an
  agent's publish that adds or changes topics or subscriptions is `409 conflict`, hint
  `events_need_a_person`, because the approval does not show them; `transports` other than `http` is `409
  runtime_not_ready` (card G-3f). `BOUND_VERSION` is 4 with that card (5 since DB-GATE-2), so approvals from before are stale.
  **The switch (`RUUM_APP_EVENTS`, and `RUUM_RUNTIME_APP_EVENTS` of the runtime API; card R-6b3) may go on only in a release after
  card EVT-A, when no server of the release before runs**: such a server publishes a stored preview without a
  look at its topics, and shows them to nobody. **The subscriptions are built** (card R-6b2, behind that
  switch): they follow the live manifest and the live bindings at each publish, rollback, trash and round
  of upkeep (`apps/events/subscriptions.rs`; section 16 of `docs/design-proposals/2026-12-22-app-events.md`).
  A new `events` API cannot be named `node` or `version`. An event that an app publishes for a person writes one audit
  entry (`app.event_published`; provisional). **`publishAppEvent` is built** (card R-6b3; section 17 of the same page): a `202`
  comes after the commit, one event goes to at most 50 subscriptions, and a preview gets `403`, as does
  a delegated token that carries an agent. Who turns the
  switch on now gets events delivered, but no page shows a lost one yet: first the list in section 18 of the same page
  (`deploy/staging/README.md`, "Events between apps").
- **Contracts between apps**: the OpenAPI or AsyncAPI file is in the archive; the deploy warns when
  a change breaks a bound consumer (the blocking check is part of step 5's pipeline, 11.2).
- Calls between tenants only through external APIs.

### Scheduled jobs as built (R-5, run 41)

A `node22` app with `jobs` in `app.yaml` gets one `POST <path>` in its live sandbox at each due
time (cron, UTC). The rules are in the module docs of `crates/ruum-core/src/apps/jobs/`; the
numbers are provisional and not measured (backlog P-250). **On with one credential on both sides**
(`RUUM_RUNTIME_JOBS_TOKEN_FILE` in `ruum-server` and `ruum-runtime-api`): on staging since card JOBS-1
(`jobs.enabled` of `charts/ruum`, `deploy/staging/README.md` "Scheduled jobs on staging"). Without it a
manifest with `jobs` answers `409 runtime_not_ready`. A deploy gives the runtime API the credential
first and the core last, so no app deploys with jobs that nobody runs.

- **Who does what.** The runtime API has no database and no signing key. So the core holds the
  queue of due times, the lease and the token (migrations 0052 `app_jobs`, `app_job_records` and
  0053, an index built `CONCURRENTLY`), and each runtime API replica asks it every 5 s
  (`/internal/runtime/v1/jobs/claim`, `start`, `address`, `alive`, `done`, behind a credential of
  their own). One due time goes to one replica.
- **The call.** No body, the headers of an internal gateway call, and a `Ruum-User` with `actor:
  app` and `sub: app:<the app itself>`, without `api` or `scopes`. A sleeping app is woken. The
  scheduler asks for the app's address before every connection, so the token never goes to a
  sandbox that got the address of an ended one.
- **One run at a time per job**, across deployments and replicas. A due time while a run goes on
  is `skipped`, and so is one of a suspended app. A due time starts up to 10 minutes late, then
  it is `missed`. No retry; a started run whose replica stops is `lost`, and its job is free
  again after about twice its lease (5 minutes with the default timeout, 33 with 900 s).
- **Only the live deployment** has a schedule; previews, a trashed app and a replaced deployment
  run none. A space over its usage cap (I-8) starts no job, and no job wakes or keeps its
  sandboxes.
- **Bounds**: 10 jobs per app, at least 5 minutes between due times, a timeout of 60 s unless the
  job names one (at most 900 s), 5 runs at a time per space, 256 per replica.
- **What the author sees**: one record per due time in the app's logs (`ruum.job`, `ruum.run`,
  `ruum.outcome`, `ruum.status`), not in the audit log. It is metered as the app's telemetry.
- **The app checks the caller**: whoever may use the app can call the job's path too. `isOwnJob(user)` of
  `@ruum/app` tells the scheduler's call from everybody else's (`actor` is `app`, `sub` is the app itself,
  no `api`, `scopes`, `on_behalf_of` or `chain`; T-470). `contracts/apps/README.md` has the rule for other
  languages, and the gallery's `AGENTS.md` files have the example.
- **Limits to know**: code that works on after the timeout is not stopped and may overlap with the
  next run. A release or a restart of the runtime API can end a run
  (T-469; design 9.11 asks for a grace period).

### The caller network gate (RT-GATE, run 33)

The runtime API (`ruum-runtime-api`: the six operations, `issueBindingToken` and the internal
gateway) takes a request only from the sandbox its token was issued to (backlog T-252):

- **The check.** After the token passes, the runtime API asks the core's internal route
  `POST /internal/runtime/v1/peer` with the app's token and the TCP peer address
  (`ruum_runtime_api::caller::CoreCallerNetwork`). The core answers from the runtime driver's own
  record of its sandboxes' addresses (`ruum_core::runtime::PeerBook`, `Services::runtime_peers`):
  the sandbox at that address must have the token's tenant, app, deployment and environment.
  Delegated tokens are checked the same way, as the app that holds them. Never a header
  (`X-Forwarded-For`, `Forwarded`, `Ruum-*`).
- **The records.** Docker: the address the engine gave the container on its app network,
  recorded when a run starts and removed before the container is asked to stop, scale to zero or
  end by a timeout, when it ended by itself, and before its sandbox (and network) is freed; a
  lookup also needs the engine to report that container running at that address. Kubernetes:
  the sandbox pods the driver made at that address, read from the API server at each lookup (a
  field selector on `status.podIP`; no cache); only a running pod without a deletion time
  answers, and a pod being deleted at the same address makes it ambiguous.
- **Refusals.** An unknown address, a stopped or replaced sandbox, another sandbox or more than
  one sandbox: `401 unauthenticated` (the error of every bad credential), and a security event in
  the log (`ruum::security`, event `runtime_peer_refused`, with IDs, the reason and the peer
  address, never the token). A record that cannot answer: `503`. A core without a record (the
  memory driver) refuses every peer.
- **Fail closed at start.** The binary needs `RUUM_RUNTIME_CALLER_NETWORK=core`; without it, or
  with any other value, it does not start. The test-only value `none-test-only` turns the check
  off; `deploy/staging/tests/runtime-network.sh` refuses it (and the old
  `RUUM_RUNTIME_REQUIRE_NETWORK`) anywhere in the staging deploy, and every mention of the
  setting must be the literal `core` (no `valueFrom`). A release build refuses the test-only
  value too.
- **Before the first request.** The per-tenant connection share of the listener asks the core's
  `POST /internal/runtime/v1/peer/tenant`, the only route there without a token: it answers the
  tenant ID of the sandbox at an address and decides no access (at most 16 lookups at a time,
  kept 5 s per address in the runtime API). The caps per app and tenant come before the core's
  `peer`, so a request over a cap reaches neither the core nor the API server.
- **Kubernetes record.** A pod answers only when its instance record's seal names its uid for
  its run and lists it as launched: a pod made again under a sandbox's name and labels (by a
  holder of the runtime token) never answers.
- **Replicas.** A workload token is checked against its deployment (replicas of one deployment
  hold the same rights). A delegated token is bound to the sandbox instance that exchanged it
  (claim `ins`, `contracts/apps/delegated-token.schema.json`): the exchange needs the caller's
  own sandbox at the request's address, and the token works only from that instance, never
  from another replica that never held the user's token.
- **Measured (T-271, run 34).** The Kubernetes lookup is one API server list and one ConfigMap
  read per runtime API request, with no cache. On staging, from a pod in the cluster with a new
  TLS connection per request: p50 32 ms, p95 43 ms, p99 86 ms (300 sequential lookups; list and
  get about 16 ms each); 8 workers at 48 lookups a second: p50 100 ms, p95 140 ms (the client pod
  was the limit). The API server's own latency was not obtained. No cache for now; a per-address
  cache invalidated by a pod watch comes before production load (backlog).

### The runtime API on staging (RT-DEPLOY, run 34)

Backlog T-253 with T-272 and T-271. Nothing of it has run on the real cluster yet: images come
only from `main`, so the first release after run 34 is the first run.

- **Deployment.** `charts/ruum/templates/runtime-api.yaml`: Service `ruum-runtime-api` (port 80
  to 8495) whenever the app runtime and the Kubernetes driver are on; the Deployment (2 replicas,
  `maxUnavailable: 0`, a PodDisruptionBudget, memory limit 768 MiB for the 512 MiB held-bytes
  budget) only with `images.runtimeApi`. The binary is built into the `ruum-gateway` image (no
  new image package); the image's label `space.ruum.runtime-api` says it has it.
  `RUUM_RUNTIME_CALLER_NETWORK=core` is a literal in the template. The runtime API has no Secret
  and no service account token: its public key sets come from a ConfigMap.
- **Keys.** `secrets-init.sh` makes `STG_RUUM_WORKLOAD_TOKEN_KEY`; the platform step makes the
  Secret `ruum-workload-token-key` and derives the key sets (kid = RFC 7638 thumbprint) of the
  workload key and of the gateway's user-token key (`k8s/ed25519-jwks.sh`; the seed goes to
  openssl only through a pipe). `ruum-server` reads `RUUM_WORKLOAD_TOKEN_KEY_FILE` and
  `RUUM_APP_USER_TOKEN_KEY_FILE` (the gateway's seed) as read-only files. One issuer,
  `https://<public host>`, for the core, the gateway and the runtime API (a staging test checks
  it).
  A key rotation (card RT-SEC, run 40, backlog T-276) publishes the new key, waits until every
  runtime API and `ruum-server` pod names it, and only then gives it to the signers. The core
  accepts its own key and the published workload keys (`RUUM_WORKLOAD_PUBLISHED_JWKS_FILE`), so
  replicas with different keys accept each other's tokens. A published key stays until the
  signers have run with a newer one for 20 minutes.
- **The keys that check a visitor** (card APP-KEYS, backlog P-97 way (a), S-74, P-91). A sandbox
  has no route to the platform, so the runtime driver puts the gateway's public app-token key set
  into it: `/var/run/ruum/app-jwks.json`, named by `RUUM_APP_JWKS_FILE`. `ruum-server` reads
  the published set (`RUUM_APP_USER_PUBLISHED_JWKS_FILE`, again every 10 s) and adds its own key.
  Kubernetes: the launch answer and each token answer (every 30 s) carry the set, and the
  supervisor writes the file (the variable only when the file is there). Docker: a read-only bind,
  rewritten in place. A rotation of the user-token key waits for every server, then 90 s more for
  the running sandboxes, before the new key signs. The SDK reads the file again when its last read
  is 5 s old, and refuses an actor it does not know unless the app sets `allowUnknownActors`
  (provisional). A sandbox made by an earlier release gets the file at its next start.
  With the keys the driver sets what the app must find in a token (card APP-ENV): `RUUM_ISSUER` (the
  server's `RUUM_PUBLIC_URL`, the issuer of its own tokens), `RUUM_AUDIENCE` and `RUUM_ENV` of the run.
  On Kubernetes they come in the launch answer (`visitor_env`), made at each start, not in the pod and
  not in the record, so an app that was deployed before gets them at its next start. An app's own env or secret with one of these names is refused (`invalid_spec`).
  A start waits for the first result of the app's health check, as a wake does
  (`InstanceStatus::warming`): until then a visitor is held, then gets `starting`.
- **DNS in sandboxes.** The new optional setting `RUUM_KUBE_INTERNAL_GATEWAY=host:port` makes the
  Kubernetes driver write `hostAliases` for `ruum.internal` and `<binding>.<api>.ruum.internal`
  at the runtime API Service's address; both drivers put `ruum.internal` and `.ruum.internal` in
  `NO_PROXY`, so binding calls never go to the egress proxy.
- **Network policy.** The core's internal listener (8493) takes traffic from the runtime API
  only among the new sources; sandboxes reach the runtime API on 8495 and never 8493; the
  runtime API reaches 8493, the sandboxes and DNS only. `ops/netpol-probe.sh` proves it.
- **Order.** `ops/deploy-chart.sh` deploys the new core next to the live runtime API (step 3a,
  marked `deployStep`), then the new runtime API (step 3b). A rollback takes the steps the other
  way, so the pair between the steps is always the newer core with the older runtime API. While
  that runtime API is from before the `peer/tenant` listener (card RT-SEC), the core keeps the
  route on 8493 too, and a last step 3c takes it away. A
  failed step 3b goes back to the newest full release; a deploy that would remove a live runtime
  API stops unless it is a rollback.
- **Release check.** `ops/runtime-api-check.sh` (run by `status.sh --checks`; the release fails
  closed): one issuer, the caller-network setting, the gateway setting, running pods; a request
  from the smoke app's own sandbox (found by the platform's own host lookup, never another pod)
  must pass, the same token from a stand-in pod must be refused (`401` and a
  `runtime_peer_refused` line for its address). With the person's two test apps
  (`STG_SMOKE_RTAPI_CALLER_HOST`): `/v1/self`, the bound API with `Ruum-User`, two forged `Host`
  headers refused (`403` or `404`), an unbound name that does not resolve. Without them the
  binding path is `BLOCKED` and the release only warns (T-253 stays open until it passes once).

### node22 apps on staging again (APPS-STG, run 35)

From 2026-12-02 every node22 app on staging answered 502 (`a sandbox start failed
code="image_not_found"`). The cause: zot deletes every manifest without a tag a day after its push
unless a retention policy says `deleteUntagged: false`, and the builder pushes app images by digest
only. The registry volume was not lost and the digests on the deployments were right.

- **Registry.** `charts/platform/templates/registry.yaml` has one retention policy for every
  repository (`"**"`, `deleteUntagged: false`, `deleteReferrers: false`, no `keepTags`): no manifest
  and no tag is deleted; garbage collection of blobs that no manifest names stays on. The config
  file's hash is in the pod template, so a config change rolls the registry pod. Every manifest is
  kept until the platform's sweep deletes it: the sweep, the per-tenant quota and the erasure of
  I613-4 (T-287) came in run 36 (see "App images: sweep, quota, erasure (REG-CAP, run 36)").
- **Lost images.** A deleted image comes back only with a new deployment of the app (its owner;
  an agent has no sign-in). A rebuild from the stored archive came with APP-HEAL (run 40).
- **Content maintenance.** A separate bug: `prune` thinned all versions of an app node, also a
  release that a deployment names, and the foreign key stopped the pass of that tenant each time
  (one transaction, rolled back: no data lost, but no expiry, pruning or chunk GC for that tenant).
  Now a version is held before the version policy runs when it is an `app_release_v1` version or a
  row about the node names it (a deployment, the desired or observed manifest of a typed node, a
  confirmed column). A held version is never pruned, takes no thinning bucket and no `keep_count`
  slot. A guard built from `VERSION_REFERENCES` (every foreign key to `versions`) probes the rest
  of the candidates; a catalog test fails when a new foreign key is not in the list.
- **Checks.** `status.sh --checks` sets `RUUM_STAGING_SMOKE_NODE22_READY=1`, so the node22 smoke
  check and the sandbox part of `ops/runtime-api-check.sh` run for real (T-280); set and empty
  turns them off. The sandbox check needed a sandbox younger than 15 minutes (workload tokens were
  not renewed, T-277) and names T-277 on a `401`. Since run 36 (card RT-TOKEN) every run gets a
  new token at its launch and a renewed one every 5 minutes; a `401` now also names the runtime
  API's logged reason (card OPS-8).

### App images: sweep, quota, erasure (REG-CAP, run 36)

The registry keeps every manifest (APPS-STG). Card REG-CAP adds what deletes them, and what
bounds them (backlog T-287, I613-4; design 6, 18). The code is
`crates/ruum-core/src/apps/image_gc.rs`; the registry client is
`crates/ruum-runtime/src/images.rs`.

- **Tags.** The builder now pushes each manifest under the tag of its deployment (the
  deployment's UUID). So the sweep can list every image, also one that a build pushed after its
  preview ended (its digest was never recorded). The push user may create, not update: a tag is
  never moved. Images pushed before the card have no tag; the sweep finds them by the digests on
  the deployment rows.
- **What stays.** An image stays while a deployment of its app names it (by digest or by tag) and
  that deployment is kept: a live deployment of the release history (every version that a
  rollback offers; which ones: "Old versions make room"), a preview that has not ended (`pending`, `running`, `ready`), or a
  deployment whose sandbox slot still counts as running (its time or its start lease). So a
  live sandbox never loses its image, also after its preview ended. A trashed app keeps its
  images, because it can be restored.
- **Grace time.** A deployment that is no longer kept protects its image for 1 hour after a
  sweep first saw it so (`app_deployments.image_unkept_at`; a sweep that finds it kept again
  clears it). A publish or a sandbox wake that read the preview just before it ended finishes
  within that time; a sandbox that starts in it keeps the image by its slot. A publish also
  checks, under the app's live switch, that the image is still in the registry right before
  the release commits (`409 conflict`, reason `image_gone`; a registry that does not answer
  stops it too, `registry_unavailable`). The sweep deletes the images of an app only under the
  same switch, with the app's rows read again under it, so no image goes between that check
  and the release; an app whose switch stays busy for 2 seconds waits for the next sweep.
- **The sweep.** Every 15 minutes (first after 5 minutes) one server at a time (since card IMAGE-LIFE,
  by a lease) sweeps every tenant that has a repository. Per tenant it lists the registry first, then reads the deployment rows
  (`AppStore::image_deployments`). A row can only stop being kept, never start again, so a row
  read after the list never needs an image the sweep deletes. A tag that no row names (a purged
  row) goes at once; an image that rows name goes when the grace time of every row that names it
  passed. It deletes by digest (a delete by tag only untags). Ended rows are marked once
  (`app_deployments.image_swept_at`; migration 0043 adds both columns, expand only). A listing of
  the registry is whole or an error: the client follows zot's `Link` header and starts again
  when a concurrent delete removed its cursor. The registry user `ruum-sweep` may read and delete
  app images (`ruum/**`) and nothing else: no push, no base images. zot's garbage collection then
  frees the blobs.
- **Failed deletes (SWEEP-FIX, run 36b).** zot answers a `DELETE` of a manifest in a repository
  it does not have with `400 NAME_UNKNOWN` (not `404`). The client reads a `400` whose errors are
  all `NAME_UNKNOWN` as "not there"; any other `400` is an error. On staging every sweep of the
  test tenant failed on such a recorded digest, so nothing was reclaimed. Each delete now stands
  alone: a failed one is logged and counted (`delete_failed` in the report and the command's
  output), the other images still go, and the row of the image that stayed is not marked, so the
  next sweep tries again. After 3 failed deletes of one app in a row, or 2 minutes, the rest of
  the app's images wait for the next sweep (the sweep holds the app's live switch; provisional
  `DELETE_FAILURES_MAX`, `DELETE_BUDGET`). A delete still running at the end of the budget is
  stopped and counts as failed. Each run tries the digests in a new random order, so images
  that the registry refuses for good, new candidates that fail, or a delete that hangs cannot
  hold back another image for ever: with `n` candidates each other one is tried in a run with a
  chance of at least 3 in `n` (1 in `n` when a hanging delete ends the run). The order keeps no
  state, so restarts, replicas, the purge and the operator's erasure need no shared memory
  (review change 1; Kimi rounds 4 to 8 at the integration rejected orders kept in memory). The purge of an app, and the operator's erasure of a deleted tenant, still fail
  while one of their deletes fails. Only a repository can be "not there": a catalog that does
  not answer with success is an error, never an empty registry; a tag list whose later page says
  the repository is unknown is read again from the start, never taken as whole. zot also sends a
  `Link` header after a full last page: after an empty page the client asks whether the cursor
  still exists (then the list is whole) or not (then it reads the list again). `run_image_sweep_check` (the sweep's plan and deletes on a test
  repository: the unneeded image goes, the needed one stays, a digest of a missing repository is
  no error) runs against zot with the staging config in `deploy/staging/tests/registry-e2e.sh`.
- **Missing rows (a brake).** A repository whose tenant row or app row is missing is not proof
  of a deletion: a server started against a wrong or restored database sees many rows missing,
  and an erasure would take the live images of every tenant. So the periodic sweep (and
  `ruum-server registry-sweep` without a tenant) never erases the repositories of a tenant
  whose row is missing: it logs an error that names the tenant and counts them as `held`. It
  erases the repository of an app whose row is missing (a build that pushed after the purge of
  its app) only after the same process saw it missing for the grace time (1 hour; a restart
  starts it again), and only when one run finds at most 3 missing tenants and apps together
  (`GHOST_BRAKE`). When it finds more, it erases none of them and logs an error. Only
  `ruum-server registry-sweep <tenant>` erases the repositories of a deleted tenant, and the
  missing apps of the tenant it names, at once.
- **Quota and headroom.** Before a node22 build is admitted (before the `202`, and again in the
  stage `build` once a build slot is held) the server measures the tenant's app images (each blob
  once per repository) and all tenants' images (for the `202` a measure up to 60 s old of this
  process; in the stage `build` a new measure):
  - the tenant's bytes plus the room for one build over the tenant quota: `403 quota_exceeded`
    (details `scope: app_images`, `used_bytes`, `quota_bytes`, `needed_bytes`);
  - all images plus that room over the registry budget: `409 conflict`, reason `registry_full`,
    `retry_after` 600;
  - a registry that does not answer: `409 conflict`, reason `registry_unavailable`,
    `retry_after` 30 (fail closed).

  In the stage `build` the same checks fail the deployment with the reason in the stage's
  error. Static deployments never ask the registry. Two builds of one tenant at the same time
  can each pass the check, so a tenant can pass its quota by at most one build per build slot.
  The stage `build` holds one of the server's push places from its room check until its build
  ended (as many places as the builder runs builds at once, `RUUM_BUILD_MAX_PARALLEL`, default
  1; it waits up to 120 s for one, then fails as "try again"). So a build that passed the check
  never waits behind other builds before it pushes. Known limit (Kimi re-review, finding 3):
  there is no reservation of room shared by the replicas. The registry can pass its budget by
  at most the room of one build per push place on each replica (staging: 2 replicas, 1 place,
  128 MiB each), which the 6 GiB of the staging volume outside the budget covers. Proposed
  backlog row: an atomic reservation of build room across replicas.
- **Provisional limits** (constants in `image_gc.rs`, to be measured): the tenant quota 2 GiB,
  the registry budget 14 GiB (of the 20 GiB staging volume), the room for one build
  `RUUM_BUILD_OUTPUT_MAX` plus 64 MiB of base layers (at least 128 MiB), the sweep every 15
  minutes, the grace time 1 hour, the drain time of builds 2 hours. The total of all tenants
  counts, per tenant, the same images as the tenant's own measure.
- **Known limit: untagged images that no row names.** Before this card the builder pushed by
  digest only. An image of that time whose digest no row recorded (the server stopped between
  the push and the stage `image`, or the preview had ended) has no tag, and the OCI API cannot
  list it: the sweep and the purge do not see it, and zot keeps it (retention
  `deleteUntagged: false`). Only staging has such images (no real tenant data). Backlog row
  proposed in the card's notes: list untagged manifests through zot's own extension API, or
  clear them once on the registry volume.
- **Erasure.** The purge of an app deletes every image of its repository before the app rows go
  (a purge hook; a registry error keeps the rows, and the platform delivers the hook again). It
  waits while a build of the app may still push (a `pending` or `running` deployment younger
  than 2 hours), and it checks that no tagged image is left. A server with the Kubernetes
  runtime but without a client of the registry (no sweep user, or the builder turned off after
  it built images) fails the purge of an app that has images, so no row that names an image
  goes before the image; it logs an error. The repositories of a deleted tenant go with
  `ruum-server registry-sweep <tenant>` in a server pod (see "Missing rows"); the command
  prints what it deleted and exits non-zero when a tenant failed, and after every run that
  deleted images of a deleted tenant (not proven yet, see "Lost app images come back").
- **When the bytes are gone.** The purge and the sweep delete manifests. The layers (the
  tenant's code and anything the build put into the image) stay on the registry volume as
  blobs until zot's garbage collection removes the blobs that no manifest names: a blob goes
  once it is older than `gcDelay` (24 hours, counted from its push) at a collection run, which
  comes every `gcInterval` (6 hours) (`charts/platform` `registry.yaml`). So the bytes of an
  erased image are gone within about 30 hours of the delete. The collection cannot be forced
  through the registry's API today; an erasure request (GDPR) must allow for that time.
  Proposed backlog row: a forced collection for erasure requests (for example a short
  `gcDelay` for `ruum/**`, or an on-demand collection), with a check that the blobs are gone.
- **Off without the sweep.** ruum-server turns node22 deployments on only together with the sweep
  user (`RUUM_BUILD_SWEEP_USER` and `RUUM_BUILD_SWEEP_PASSWORD_FILE`). Without them, or with the
  password file missing, it logs an error and keeps node22 off: unbounded images would fill the
  registry for every tenant.

### Old versions make room (IMAGE-LIFE)

Decision 0011-2; backlog T-304, W2S-4 (of 2026-11-13), T-303, T-311, T-301 (the erasure half), T-306 and
I6-3D-3. The code is `apps/image_gc.rs`, `apps/static_gc.rs`, `apps/sweep_lease.rs` and the store.

- **The rule.** The live version and the last 10 different versions before it stay, in the order in which
  they last went live. Going back to a version is a new release, so that version is the newest again.
  Releases with the same content (the same image; for a static app the same archive) count once and stay
  or go together, so going back and forth pushes nothing out. When a lost image is rebuilt, every release that named it
  moves to the new one, and the two images count as the same content (`app_image_heals`), so the version still counts
  once, also when a release commits at that moment or a server of the release before rebuilt it. The sweep gives up all
  releases of a version together, or none. A release also stays while an open request of an
  agent names it (24 hours, or 15 minutes after a yes), counted with the database's clock (`app_approvals.kept_until`), so
  also when the server that wrote the request is behind, and its image while a sandbox still runs on it (a
  visitor, a scheduled job). A digest that anything kept names is never deleted. `KEPT_RELEASES` holds the 10.
  A preview that was published keeps an image of its own until it ends (7 days without a visit), so a space
  that publishes very often in one week still has to delete previews when its images reach the quota.
- **What a person sees.** The version stays in the list with `AppDeployment.reclaimed_at` and without the
  button "Go back". `publishAppDeployment` and `restoreVersion` answer `409`, reason `version_reclaimed`, before
  anything changes; no rebuild starts for it. A rollback now also looks for the image, or for the
  files of a static site (`version_files_gone`), before it touches secrets or tables.
- **Order.** The platform writes `artifacts_reclaimed_at` first and deletes then, so a server that stops half
  way leaves no version that only looks usable. The next sweep finishes, also when the switch is off again.
  An image keeps its grace time of 1 hour after a sweep first saw it old.
- **The clocks of servers.** The order is that of `created_at` of the releases, which a server writes from its own clock. A
  trigger in the database puts a new release after the newest one of its app, also for a server of the release before,
  and a second migration puts the older releases in the order of the journal (a release whose entry the retention deleted
  is older than those that have one). It locks no table, so apps are served and
  published meanwhile; only an app whose releases were out of order waits with its next publish until the migration ends.
- **An agent's request against a sweep.** The mark and a request for the same version (also a person's yes to it)
  take turns on the version's row in the database: either the request keeps the version, or it is refused with
  `version_reclaimed`.
- **One server at a time.** Each sweep has a lease in the platform's database (`app_sweep_leases`; the
  database's clock decides, and only the platform's own context can read or write it). The holder renews it
  while the sweep runs, however long that takes, and stops when it cannot renew it in time or another server has
  it. To stop means: the delete that runs ends, with its lock held, and no other one begins. After a run the next one waits (14 minutes, 55 for static sites). The operator's
  `ruum-server registry-sweep` takes no lease; the live switch of each app keeps the two apart.
- **Fewer calls.** The bytes of a space come from its own apps, also the purged ones that still have a
  tombstone, and not from the registry's whole catalogue. (The repository of an app that was purged before this release has no
  tombstone: its late images count only for the total of all spaces, until the sweep erases them.) The sweep deletes at most 5 images per hold of an app's live switch, and images that the
  registry refused before go last (T-311). Still open of T-303: the total of all spaces is read from the
  whole catalogue, at most every 60 seconds per server and before each build.
- **Purged apps.** The purge of an app that had a server runtime leaves a tombstone
  (`app_image_purge_tombstones`), the proof that a missing app row is a purge and not a wrong database.
  It goes 2 hours after the purge, once the repository lists no image (the registry cannot list an image without
  a tag, T-302: the sweep does not see such an image, with or without a tombstone). Apps that were always static leave none.

**Three switches, all off.** Nothing new is deleted until the owner sets one of them to `on` for `ruum-server`
(they are not in the chart, which means off):

| Setting | On: | Read before, one line per sweep in the log of `ruum-server` |
|---|---|---|
| `RUUM_APP_VERSION_RECLAIM` | old versions lose their image or files | `swept app images` (every 15 minutes): `would_reclaim_releases`, `would_delete_release_images`, `would_free_release_bytes`; `swept the static sites` (every hour): `would_reclaim_releases`, `would_delete_release_files`, `would_free_release_bytes` |
| `RUUM_APP_TOMBSTONE_ERASE` | images that arrive after the purge of their app go at once, without the brake and the grace time | `swept app images`: `would_erase_tombstoned` (repositories) |
| `RUUM_STATIC_DELETE_LEGACY` | the old copies of static sites in the blob bucket go | `swept the old copies of static sites in the blob bucket` (every 5 minutes): `would_delete` (objects), `would_free_bytes` |

- **How to read the counts.** They are what would go in the first hours after the switch goes on, over all
  spaces, and not what the next sweep deletes: the first sweep with the switch on only starts the grace time of 1 hour
  of the old images. Bytes of images are what the registry frees; zot frees them within about 30 hours.
- **Not before the release after this one.** A server of the release before does not know
  `artifacts_reclaimed_at`. It refuses a rollback to a deleted version too, because it looks for the image
  (`image_gone`) or copies the files of the site (an internal error; nothing goes live). But its sweep takes the image for a
  lost one and rebuilds it. So `RUUM_APP_VERSION_RECLAIM` goes on only when this release is the oldest one
  that can run: one release later, and off again before a rollback of the platform past it.
- **`RUUM_STATIC_DELETE_LEGACY` first, for static sites.** While the old copies are there, the sweeper copies
  the deleted files of an old version back every 5 minutes. The versions stay refused, but the space frees nothing.
  The release before card I6-3D cannot serve its sites after this deletion.

### Lost app images come back (APP-HEAL, run 40)

Backlog T-288 and T-286. Before this card a lost image (a lost registry volume, the zot bug of
run 35) broke a node22 app until its owner deployed it again. Now the platform rebuilds it, and
the owner does nothing. `crates/ruum-core/src/apps/image_heal.rs` is the full description.

- **What.** Only a release of the release history: a live deployment with an app version (the
  live one, or one a rollback offers) of a server runtime with a recorded digest. A preview is
  never rebuilt. The input is the release's own stored archive (`archive_chunks`), checked
  against its stored size and BLAKE3 hash, so no newer file of the source folder reaches the
  image; no secret and no binding (the builder's input has no field for them), the build limits
  and the timeout of every build. The identity is the release itself (tenant, app, deployment,
  live), so the image goes to the app's repository under the release's tag, and the sweep keeps
  it with the release. The release then names the new digest (`replace_image_digest`, only from
  the lost one), and so does every other release of the app that named the lost image. A real rebuild gives a new digest (the base image or `npm ci` may differ); the
  memory builder gives the same one.
- **When.** A sandbox start fails with `image_not_found`: the directory asks the hook, which
  asks the registry itself (the driver's error alone never builds), and the answer is `starting`
  while the rebuild runs (no gateway `502`, so the automatic rollback does not count it), with
  no new start of that key for 5 s. When no rebuild runs (the bound is used, one failed less
  than 30 minutes ago, the source is gone), the app is "not running" as any app that does not
  start, so an automatic rollback in its watch window can act; a server then asks nothing about
  that deployment for 60 s (5 s when the registry did not answer), or until it names another
  image. An instance that scaled to zero has no image to wake with either: the wake asks the
  registry first and answers `image_not_found`, the instance stops, and the start in its place
  takes the same way (a registry that does not answer stops no wake). The sweep's inventory: a
  kept row whose digest the listing does not hold (at most 20 read and asked, 2 rebuilds per
  tenant and sweep; the live one first). A rollback (or publish) to a release whose image is
  lost: `409 conflict`, reason `image_rebuilding`, `Retry-After: 120`; an agent's approval is
  not used by that answer, so the same call works after the rebuild (within the approval's 15
  minutes); a repeated call asks the registry at most every 5 s per server. An operator:
  `ruum-server image-heal <tenant> <app>` in a server pod, which waits for the end. A tenant
  whose repositories are all gone is not swept, so for it the start and the rollback are the
  triggers.
- **Bounds and audit.** Table `app_image_heals` (migration 0048): one row per rebuild (trigger,
  lost and new digest, end, reason, the issue), the actor is the app. At most one rebuild of a
  deployment runs (a claim of 18 minutes, renewed while it runs; a rebuild that loses it stops
  at once and ends at least 6 minutes later, when no push it sent can still commit; a crashed
  server's rebuild is taken over and recorded `abandoned`; a server that stops in a rollout
  counts as crashed too, so its rebuild waits for the end of the claim), at most 10 per tenant per 24 hours
  (5 of them for the sweep and releases, so a visitor of the live app always finds room), 30
  minutes after a failed rebuild of the same deployment, under the tenant's advisory lock. Each
  rebuild holds a build slot of the workspace, a push place of the server and checks the
  tenant's image quota (REG-CAP). The server log gets `ruum::audit` lines
  `app.image_heal_started` and `app.image_heal_ended`. The tenant's audit log gets
  `app.image_rebuilt` (actor: the app; the deployment, the old and the new digest, the trigger;
  `command` when an operator asked; `other_deployment_ids` for the releases that moved with it) in the transaction
  that moves the release.
- **A rebuild that did not end, and a purge.** The push user cannot move a tag. A rebuild that
  pushed and stopped before the release named the new digest left its image under the release's
  tag: the next rebuild adopts it (the registry is asked for that tag, never a cache) and builds
  nothing. The purge of an app waits for a running rebuild (`409`, tried again), none begins for
  an app in the trash, and a rebuild whose release is gone at its end deletes the image it
  pushed. Only a rebuild with a live claim moves a release to its image. `registry-sweep
  <tenant>` for a deleted tenant fails when images are there again after it: a build or a
  rebuild that ran at the deletion pushed meanwhile. A run that deleted images also ends with an
  error ("not proven yet"): run it again 2 hours after the deletion (no build lives longer). The
  erasure is proven when that run deletes nothing.
- **Source gone too.** A missing chunk or a hash that does not match ends the rebuild
  `source_gone`: none begins again for that deployment, the app shows the gateway's "not
  running" page, and the owner gets a monitoring issue in the app's folder (actor: the app,
  fingerprint per deployment, so once). A failed build, a build that ran out of time, a full
  image quota or an archive larger than the plan allows now also tell the owner; a busy builder
  or a registry error is tried again later.
- **Source versions held (T-286).** Content maintenance holds the file version that a kept
  deployment (a release of the release history, or a preview that has not ended) names as its
  `file` source, and the file versions it packed from a folder (`source_files`), like the
  versions of APPS-STG. Migrations 0049 and 0050 add their indexes (`CONCURRENTLY`). A
  deployment is inserted only while the versions it was packed from still exist (it locks them;
  `409 conflict` when maintenance just removed one: deploy again), and maintenance locks its
  candidates and reads again who names them before it deletes, so no gap is left between the
  read of a source and its row. The source of an ended preview is a record only: its versions
  may be pruned. Only the Postgres stores hold versions; the in-memory content store knows no
  deployments, as for the versions of APPS-STG.
- **Staging check.** `deploy/staging/tool.sh bash deploy/staging/ops/image-heal-check.sh
  --tenant <uuid> --app <uuid> --host <host> --body ruum-node22-smoke`: it deletes the live
  image of the smoke app (`ruum-server image-heal <tenant> <app> --drop-for-check <host>`, which
  also stops its instances, and deletes nothing when the host is not the app's, the stored
  source is damaged or a release of the app runs; it holds the live switch, like the sweep) and waits until the host answers 200 with its text again (default 15
  minutes), with no `502` meanwhile and an `app.image_heal_ended` line with state done for the
  deleted digest. A drop that fails after the delete makes the script ask for the rebuild
  itself.

### Idempotency keys and refresh tokens (IDEMP-1, run 43)

- **What the table keeps.** `idempotency_keys` holds no rows of a tenant's database, no OAuth
  code and no answer over 256 KiB (provisional, not measured). A `queryDatabase` in read mode or
  with an error gives its key up; in write mode an answer with rows is kept as `409 conflict`.
  The trigger of migration 0076 holds the same rule for a server of the previous release.
- **Deploy note.** No migration changes the rows that exist. The server never gives out an old
  answer that holds rows or a code, and such values are gone from the table a day after the
  last old server ended (the key expires after 24 hours, the sweep is hourly). They stay in the
  WAL and the backups until their retention ends.
- **A client that goes away.** A write with a key runs in a task of its own, from the claim of
  the key to the stored answer. A broken connection or the request timeout ends only the wait.
  The task may run 10 more minutes; after that it is stopped and the key stays taken. A caller
  has at most 32 such tasks and a server 256; a write over that stops when its client goes away,
  and its key stays taken (all provisional). At shutdown the server waits for these tasks within its grace time.
- **When a key is given up.** After a panic, a server error, a `429`, a refusal with `Retry-After` (a
  busy tree; the integration of run 46) or an answer marked as "nothing written". Not when the write is known to be committed (`idempotency::write_committed`): then a
  retry gets `409 conflict`. `queryDatabase` says so, because its query log comes after
  the commit in the tenant's database. The operations that are one write of a store say so with
  `idempotency::single_write` (items, content, sharing, spaces, new databases and issues): their
  stores read the row and the rights after the commit. Operations of several steps (apps,
  deployments, templates, branches, migrations, undo) do not, because a retry must go on with the
  same key; what they do after their last commit is a backlog row.
- **A rollback within a day.** `replayable` is a rule of the new server. An old server gives out
  the answers with rows or a code that an old server stored before migration 0076, to the same
  caller with the same key, as it always did, also when the caller lost the right since. So do
  not roll back on purpose in the 24 hours after the last old server ended: fix forward. When a
  rollback cannot wait, run this first, as a superuser or with `ruum.system` set to `on`:

  ```sql
  update idempotency_keys set response_body = response_body where response_body is not null;
  ```

  It sends every stored answer through the trigger of 0076, which puts `409 conflict` in the place
  of each answer with rows, a code or more than 256 KiB. The keys stay taken, and no request can
  write twice. After 24 hours no such answer is left. A failed rollout that Helm rolls back by
  itself changes nothing: the old servers never stopped giving these answers out.
- **Operations without sign-in** (`security: []`) run outside the layer, so an ended session
  never refuses a share link. A test compares the list with the contract.
- **Refresh tokens.** `agent_oauth_spent_tokens` (migration 0077) keeps the hash of each spent
  token of a live grant for 30 days. Triggers on the grants fill and clean it, so the rotations of a
  server of the previous release count too. When one comes back, the grant ends and the tenant's audit
  log gets `agent.oauth_reuse_detected`. There is no grace time for two parallel refreshes: in
  that time a thief who refreshed first would stay unknown, because the real client drops its
  token after the refusal and never sends it again.
- **Lock order.** An OAuth code, then the agent row, then the grants of the agent, everywhere.

## Agents and data (8.5), workspaces (11.1, 11.2)

- An app's database bindings use the app role kinds that step 2 reserved (decision 0004-32),
  built by the step 2 databases area as card **D-5** (below): the app principal gets a LOGIN role
  per binding, short-lived password, through the pooler; the privacy filter does not apply to the
  app itself (it is the owner's code with the owner's grant), but every agent that reads the same
  database through the query API still gets the lens.
- Agents do not use live apps through the gateway in step 3 (S1): a live app would show them raw
  personal data that the 8.5 lens masks in the same database. They use previews, which run on
  masked branches.
- Previews get masked branches (decision 30), so a preview never copies real personal data. Until
  D-3b lands, a preview binds a `schema_only` branch (migrations plus the manifest's seed data);
  see "Step 2 cards this step waits for".
- Migrations in `app.yaml` carry their column classes (`-- ruum:classes`); the publish approval
  lists the planned columns and unconfirmed telemetry fields in one place, and the person
  confirms both in `decideAppApproval` (`classes`, `telemetry_fields`). In a person's own publish
  the classes are suggestions too, confirmed with `classes` (PUBLISH-2).
- Step 3 builds what step 5's sessions need: previews, the check result, issues and their events,
  telemetry by API and MCP, and the `RuntimeDriver` with workload kinds `service` and `job` (step
  4's builds and step 5's session sandboxes add kinds, not a trait change).

## Operations (design 19)

New action types for the operations policy (`docs/ops/policy.yaml`, a person signs it; added by
card I-7 as a proposal, never in force without the person):

| Action | Class | Why |
|---|---|---|
| `app.restart` | green | within budget |
| `app.rollback` (automatic, layer 1) | green | design 9.6; also outside the swarm |
| `app.scale` within the plan | green | |
| `app.block` (abuse, phishing) | amber | design 13, 19.2 security role; two agents |
| `app.unblock` | amber | |
| `domain.revoke_certificate` | amber | |
| `tenant.approve_public_apps`, `tenant.approve_custom_domains` | red | decision 22: a person (platform admin) |
| `telemetry.delete_end_user` (crypto-shred of one end user on request) | amber | GDPR erasure, design 9.6; account deletion and member removal shred automatically |

Runbooks: a sandbox escape suspicion, an egress abuse, a phishing report against a public app, a
failing certificate renewal, an erasure request. Game days on staging (19.5) add "an app floods
the egress proxy" and "a preview tries to reach the live database".

**Limits of the core pool (card CORE-3, T-247, T-259)**: `ruum-server` opens every connection to the
core database with `statement_timeout` 120 s, `lock_timeout` 100 s and
`idle_in_transaction_session_timeout` 60 s (`ruum_core::db_pool`, in the start-up packet). So a
write that never gets its answer (the final write of an automatic release, a cleanup write, a
publish) ends, rolled back for certain (Postgres never cuts a `COMMIT` by the statement limit),
and the app's live switch is free again. The client gets
`503 unavailable` with `Retry-After`; the log line is an ERROR with the SQLSTATE (`57014`,
`55P03`). The values rest on a measurement on the build server (the constants name it;
`nodes::statement_times_tests` repeats it; an unoptimised build, not staging): in a space with
200,000 files, 600,000 versions, 400,000 completed uploads and a grant and a revoked share link on
each file the longest statements that end are two steps of the purge of a folder with all the files
(77 s and 46 s), then its trash (11 s); 120 s is what a request has anyway. The lock limit rests on an estimate: a copy of 2,000 nodes held the tenant's journal
counter for 17.7 s, so the largest copy (10,000 nodes) would hold it for about 90 s; that copy was
not measured. **What exceeds the limits**: a search inside a folder of 200,000 files is cut at 120
s (over 3 minutes without the limit; 1.9 s with 20,000 files), and the whole purge of such a folder
takes 278 s, so its request ends first and the content stays in the trash (13 s with 20,000 files).
Neither fitted in a request before. The purge was far worse without the indexes of migrations 0055
to 0069: Postgres scanned a table for each deleted row, for 15 foreign keys. 0055 to 0059 are for
`versions.restored_from`, `nodes.head_version`, `nodes.parent_id`, `uploads.node_id` and
`uploads.parent_id` (a completed upload keeps its row). 0060 to 0063 are for `grants.node_id`,
`share_links.node_id` (a revoked link keeps its row), `share_index.node_id` and
`share_index.grant_id`: the purge deletes these rows first, but the checks still read the dead
ones. 0064 to 0069 are for keys whose rows do not come from the files of the folder, but whose
number a tenant decides (agents, template setups, typed nodes, confirmed columns, deployments).
**A new table with a foreign key to a table that the purge deletes from needs an index for the
key**; `nodes::purge_index_tests` reads the keys from the catalog and fails without it. Without 0055 to 0057 the delete of the
versions alone took 273 s with 20,000 files; without 0058 and 0059 the delete of the nodes was cut
at 120 s with 20,000 files that have two uploads each; without 0060 to 0069 the purge of 20,000
shared files took 86 s. In plain SQL, with 10,000 files and 10,000 rows in each other table, the
deletes of the grants, versions and nodes took 101 s without 0060 to 0069 and 3.3 s with them. The check of `nodes.head_version` runs inside the `COMMIT`,
which no limit ends. The price: a save of a file writes one more index entry and is no longer a
heap-only update of `nodes` (about 0.1 ms per save); an upload also writes its row into one of the
two upload indexes, and a grant, a share link and a deployment into theirs (not measured). Exceptions: the migration step has no limit;
maintenance (identity sweep, content maintenance) may run statements of 10 minutes; a transaction
that is idle because it guards work outside the database (the live switch, site, migration and
error-group locks, a provider delivery, a mail, the database role lock, a purge) has no idle
limit. **A new transaction that calls out (an engine, a mail server, an object store) for more
than a few seconds needs `db_pool::hold_while_idle`, or it loses its locks after 60 s.** Not
covered: a lost network path between the core and Postgres, which ends with the TCP keepalive;
the pools of the gateway.

### The purge of expired trash (FILES-SAFE, run 43)

`RUUM_TRASH_PURGE` on the server: `off` (default), `count` or `on` (`nodes::trash_sweep`). It
deletes data of users for good, so a person decides the start. The steps:

1. Every server runs this release and card TREE-1 (a purge spares an item that was restored to
   another folder; large permission changes are split).
2. Set `count`. Every hour the log has, per space, the roots, the nodes and the bytes that are due.
   All items whose period ended before this card are due at once.
3. A person reads the numbers and sets `on`. Each round purges at most 100 roots per space, each in
   its own transaction, with `node.purged` and `reason: expired`.

`off` stops it at the next restart. A purge cannot be undone except from a backup. The chart does
not set the variable, so staging keeps `off`.

An agent whose scope is a purged folder does not stop a purge. It keeps the ID of the folder and
reaches nothing; the audit log has `agent.updated` with `scope_root_purged`.

### Switching the data cluster on (backlog DS-2, card DB-GATE-2)

The checklist for the day on which customer databases go on. Nobody has done it on the real nodes yet. The commands are
in `deploy/staging/README.md`, "Turning it on". Do the steps in this order; when a check fails, stop and go back
as the step says.

**Before: what the owner confirms.** Ask all five in one message.

| Question | What it is |
|---|---|
| P-283 | After a migration only the bound apps and the people with rights may call or read what was open to everybody in the database. |
| P-287 | A renamed secret column stays secret until a person confirms its class. |
| P-293 | Databases of the team's own test apps may go on on staging (question 38; the volume was approved on 2026-12-23). |
| P-298 | An agent's change that can start code of a database with a secret column is refused, not asked (decision 0004-41, question 49). |
| DS-3 | The owner makes a backup key and a bucket for the data cluster only. Without them its backups go to the bucket of the platform, with the key of the platform. Best before step 3, at the latest before customers outside the team. |

**Before: what must be true.** Check each one on the day, not from memory.

- [ ] The backlog has no open row that says "before the data cluster goes on".
- [ ] The live release AND the release before it contain runs 50 and 51 and card DB-GATE-2. The platform step checks
      it by the label `space.ruum.data-cluster` of both images (`pooler-2`) and refuses an older one. So two releases
      with `DATA_CLUSTER=off` come first (DBR-6: a server of an older release does not know which version of an
      app holds a role).
- [ ] The record of the releases is whole: `kubectl -n ruum get configmap ruum-release -o jsonpath='{.data.server}{"\n"}{.data.previous}{"\n"}'`
      prints two lines, an image by digest and a commit. When one is empty, stop (T-639).
- [ ] Every pod of ruum-server runs the live release. First `kubectl -n ruum rollout status deployment/ruum-server` must end
      with "successfully rolled out". Then this prints the image of each pod; each is the image above, Running and ready, none is
      terminating, and there are as many as the Deployment asks for:
      `kubectl -n ruum get pods -l app=ruum-server -o custom-columns='POD:.metadata.name,IMAGE:.spec.containers[?(@.name=="server")].image,PHASE:.status.phase,READY:.status.conditions[?(@.type=="Ready")].status,TERMINATING:.metadata.deletionTimestamp'`
- [ ] No database has a restore point from before migration 0086 (T-555). On a cluster that was never on there is none.
- [ ] The data cluster holds nothing of an older release. On a new cluster this is true. If one of an older release is
      used again, first list the databases `d_...` that no row of `databases` names, and decide about each one.
- [ ] `status.sh --checks` has no FAIL; the disk of the data node has the room that the README asks for.

**The steps.**

| # | Do | Check before you go on | Way back |
|---|---|---|---|
| 1 | Run `secrets-init.sh`. Make the package `ruum-postgres-data` public (the person, once). | The two `STG_PG_DATA_...` values exist (names only; do not print them). | Nothing to undo. |
| 2 | Run `scripts/pooler_check.sh` on the image that `DATA_POSTGRES_IMAGE` will name. | "all checks passed". It covers the set-up, the pooler and the reader of the restore test. | Nothing to undo. |
| 3 | On main: `DATA_CLUSTER=on` and the digest of `DATA_POSTGRES_IMAGE`. Then `up.sh` (the plan only). | The plan shows ONE new volume and a changed machine config of the data node. Nothing is replaced or deleted. | Revert the commit. |
| 4 | `RUUM_STAGING_APPLY=yes up.sh --apply`. | The volume is `ready` on a disk of its own. The set-up of the cluster (`GRANT SET ON PARAMETER temp_file_limit`, the roles) runs BEFORE ruum-server gets the address (T-483): the platform step does it in this order and gives no address when the set-up or its check fails. | `DATA_CLUSTER=off` and the platform step. |
| 5 | Wait until ruum-server has restarted with the address. | Every pod is Ready and `ops/data-cluster-check.sh` has no FAIL. A NOTE about the restore test is right at this point. | As step 4. |
| 6 | Make a full base backup (`check-backup.sh` with `CHECK_BACKUP_CLUSTER=ruum-data/data`). | It ends without an error; the newest base backup is in the bucket. | As step 4. |
| 7 | `status.sh --netpol`. | No path to the data cluster is open that must be closed. This is the first run under the real network policies. | As step 4. **At once**: an open path is a hole. |
| 8 | The test app (README, "The test app"): make, migrate, branch, publish. Then `ops/data-app-check.sh`. | All checks pass: verify-full, no other database, the memory limit, stand-ins in the preview. | Delete the test app and its databases, then step 4. |
| 9 | `kubectl -n ruum exec <pod of ruum-server> -- /usr/lib/postgresql/17/bin/pg_dump --version` (DS-4). | It says 17, the same major version as the data cluster. No operation of the API calls the export of the engine yet; CI exports a database with the program of the image. | The switch can stay on. |
| 10 | As an agent: a destructive statement, and a migration that renames a secret column. As a person: a preview whose migration renames that column, up to its publish dialog. | The statement waits for a person. The migration of the agent is refused (`403 class_read_required`). The publish dialog shows the class that the column has now, Secret (T-595). | As step 4 when one of them ran without a person. |
| 11 | A restore in place (`--delete-rows`, then `--expect-rows N`), then `ops/restore-test-data.sh`. | The rows are back; the restore test passes; the NOTE of step 5 is gone. | As step 4. No customer data before the restore test passed. |
| 12 | Look again after one night: `status.sh --checks`. | A base backup younger than 26 hours, the WAL is archived, the disk under 80 %. | As step 4. |

**After: the rules while it is on.**

- A rollback goes to the release before, and not further. An older server must never run next to the data cluster, also
  not for a minute. If a release must go back further, first switch the data cluster off.
- **The way back** is always the same: `DATA_CLUSTER=off` on main and the platform step. ruum-server then has no
  databases, and apps that use one do not start. The databases, the backups and the volume stay. To switch it on
  again, start at step 4.
- Before customers outside the team: DS-3 (when it is still open), DS-5, DS-6, DS-7 with T-495, DS-8 and T-584.

## Costs and metering (design 21)

| Meter | Level (21.2) | Charged to | Source |
|---|---|---|---|
| instance seconds and memory of live app sandboxes | counters per app, hourly | the app and its space | runtime driver |
| instance seconds of previews | counters per app, hourly | the deployer | runtime driver |
| build minutes (`node22`) | each event | the deployer | builder |
| checks (headless browser minutes) | each event | the deployer | apps area |
| migrations at deploy | each event | the deployer | apps area |
| requests through the gateway | counters per app, hourly | the app | gateway |
| egress bytes, live and per preview | counters per app, hourly | the app; a preview's egress the deployer | egress proxy |
| image, static and archive storage | daily snapshot | the app | blob store |
| telemetry bytes ingested and stored | counters per app, daily snapshot | the app | processor, Loki/Mimir/Tempo |
| app events: accepted, deliveries tried, bytes stored | counters per app, daily | the app | apps area (card R-6) |
| custom domains (certificates) | each event | the app | gateway |

Previews, builds, checks and migrations belong to the deployer (`actor` / `on_behalf_of` of the
deploy), so agent budgets and hard caps work (21.5). Live traffic, instances, egress and
telemetry are charged to the app and its space; the publish actor is metadata only. **Visitors
are never recorded in meters** (pairwise personal data; 21.5 restricts per-user views). The egress
proxy and the gateway find the app from the network or workload identity, never from a header
that the app sends. At a hard cap previews stop first; the live app keeps serving until the
space's hard cap, then it is `suspended` (reason `over_limit`). `AppUsage` has `build_seconds`,
`check_seconds` and `storage_bytes`. The plan limits of `AppPlanLimits` are configuration, not
code, and placeholders until the cost agent has staging costs (21.4); prices are a decision of the
person.

**The stored usage** (card I-8, run 41; migration 0051; provisional). `crates/ruum-core/src/usage/`:
every server process adds its meters up in memory (`BufferedSink`) and writes them every 5
minutes and when it stops, as one batch per space. So a request costs an addition in memory, and
an app one row per meter, payer and hour (`app_usage_hours`). The payer is the app, a user or an
agent with its user; any other principal is refused, so no visitor reaches a meter. Builds,
checks, migrations and certificates are stored one by one too (`app_usage_events`). A batch has
an ID and counts once, also when it is sent again. A process that crashes loses at most 5 minutes
(an undercount).

- **Sources**: the runtime driver and the builder (`RuntimeMeter`: live to the app, previews and
  builds to the deployer of the deployment, the rebuild of a lost image (APP-HEAL) to the app;
  a run counts while it goes on, and `app_usage_runs`
  keeps what is counted of it), the egress proxy (`POST /v1/usage/batches`, both
  directions: the proxy repeats a batch until the core confirms it, and its ID makes it count
  once; the core charges only a deployment of its own records with that space, app and
  environment, so the bytes of a start before a release that fails count for nobody), the telemetry pipeline, migrations and certificates. Requests come from the counts that
  the gateways report to the core already (card W-3c; live deployments only, also replaced
  ones): `app_usage_slots` keeps the highest count of each gateway slot and hour, and only the
  difference is added, to the hour of the report. The core takes the counts only with the
  gateway's credential (`RUUM_GATEWAY_TELEMETRY_TOKEN_FILE`, `401` without it), for usage and for
  the automatic rollback. Storage is one
  measurement a day per space (`app_storage_days`: static objects, images, kept archives), because
  the static objects are shared by content between the apps of a space.
- **`Usage.apps`** of `getLimits` is the current month (UTC), a few minutes behind.
  `instance_seconds` holds live apps and previews. `check_seconds` is 0 until a card runs
  headless checks. App event messages are not metered yet.
- **Hard caps** (`usage/caps.rs`): per meter one cap for the previews and one for the space. At
  the first, previews answer `over_limit` (`503`), their instances stop and
  `createAppDeployment` answers `403 plan_limit_reached`. At the second, the live apps are
  `suspended` (reason `over_limit`) too, and a publish or a rollback is refused. Nothing is
  deleted; the apps serve again when the space is below its caps (a new month, a higher cap or
  none). **Every cap is off for every plan**: the design gives no numbers, and no app may stop
  because of a guessed limit. Each replica compares the stored sums with the caps every 5 minutes.
  App-to-app calls and the automatic rollback follow the caps too. When the sums or a plan
  cannot be read, nothing changes: no app stops and none starts again, and a replica that starts
  takes the stored suspensions (`app_usage_suspensions`) before its first request.
- **Room in memory**: what waits for the store is bounded per space (20,000 rows) and in all
  (200,000, a hard ceiling). A space may use half of that freely; the other half is kept for the
  first 100 rows of each space, so one space never stops the metering or the telemetry of
  another. A batch that cannot be stored for 5 days is given up. While the room of a space is full
  (a long outage of the database), all its telemetry is refused, also for a counter that waits
  already (T-588): nothing of the batch is stored or charged, the collector's answer is `503`
  (gRPC `UNAVAILABLE`) and says to try again, and the shipper reads the lines again. The
  browser script does not read the answer, so a browser's batch is lost then.

**Workspace limits on sandboxes and builds** (decision 0009-2, card LIM-1; migrations 0026 to
0028). A workspace may have at most `RUUM_WORKSPACE_MAX_SANDBOXES` (default 4) node22 sandbox
instances that run or start, live and previews together, and `RUUM_WORKSPACE_MAX_BUILDS` (default
1) builds at once; `tenants.max_sandboxes` and `tenants.max_builds` override them per workspace
(operator SQL only). What counts: a slot whose `active_until` has not run out (moved on while the
instance answers, at most once per `idle / 3`; `active_for` is idle + `idle / 3` + 30 s, about 20
minutes with the default idle of 15 minutes) or a start that holds a live lease. A sweep that sees
an instance scaled to zero, stopped or gone stops its count (a compare-and-set on the slot's
version, so a newer wake is kept). A start or a wake is admitted under a per-workspace advisory
lock (`lock_timeout` 10 s, fail closed) in the same transaction as the slot claim; over the limit
the gateway serves its own page (`503`, `Retry-After: 60`, names no app or space). A build slot
covers the build and the start check of a node22 preview and the start before a publish; a
preview waits (stage `build` `pending` with `workspace_limit_reached`, `details.waiting: true`;
polled every 3 s; failed after 15 minutes, reason `build_slots_busy`); a publish answers `429
workspace_limit_reached` (`Retry-After: 30`). A lost build lease stops the work. A build slot is
freed when the pod deletion was accepted (backlog T-143). The defaults are provisional (backlog
O-63). The trash has no scan cap (decision 0009-3): `listTrash` pages with
`rules::TRASH_SCAN_PAGE` (1000 checked rows a call) and never answers a lasting `503`.

**Plan changes by a platform admin** (card PLAN-ADMIN, run 37; part of C-4; provisional, P-230).
The plan limits are code constants (`apps/plan.rs`, `versions/policy.rs`); a space's plan is
`tenants.plan`. `setTenantPlan` (`PUT /v1/platform/tenants/{tenant_id}/plan` in
`contracts/admin/openapi.yaml`) sets it to `free`, `personal` or `team` with a required reason;
only a platform admin with a sign-in from the last hour may (the same `403` for everyone else,
read before the body). The write and its audit entry `platform.plan_changed` (plan before and
after, reason, the admin's role in the space, the lowered limits; no IP, user agent or sign-in
identity) are one transaction in the space's context, with a compare-and-set on the plan read at
the start (`409 plan_changed`). Every limit reads the plan when it runs, so the new limits apply
at once. **A downgrade over a count is refused** (`409 plan_over_limits`, `details.over`: apps,
members, agents, storage with static-site objects, database counts, branches; no override): the
space's people choose what goes (design 21.7, "never drop user data silently"). **Other lower
limits** (versions kept, trash and preview days, app memory and instances, telemetry days) act
later, so they need a confirmation: the first answer is `409 plan_lower_limits` with the list and
`details.confirmation` (SHA-256 of the plans and the exact list), and the admin sends that value
back. A move from Free lists `version_count` (Free keeps versions 30 days with no count). The
same plan again is `200` with no write.

**Plan limits under races (card PLAN-2, run 38; provisional, P-231).** The tenant row is the
limit lock. Every count-increasing write that a plan limits takes it and reads the plan under
it: agent registration and re-enable (a re-enabled agent now counts against the limit, T-315),
member accept and role change in one transaction (`for no key update`); app, database, branch
and restore-as-new create hold it in a transaction of its own (`LimitHold`: its own connection,
at most 8 per process, one turn per tenant, a 20 s wait, then `409` "busy" with
`Retry-After: 5`; idle 60 s and statement 30 s backstops) from the count until the row is
written, never during provisioning; file commits take it `for share` and check the storage
quota again under it. The plan change takes the site lock (only when storage gets lower), then
the hold, and counts, checks and writes under it, so no space ends above a limit after a
concurrent create (T-314). **Typed copies count too** (card LIMITS-3, T-319): `copyNode` of an
app or a database, alone or inside a folder copy (all its copies together), takes the hold
before its transaction, counts each copied app and database against the plan read under it
(`403 plan_limit_reached`, nothing made), and keeps the hold until the copy has committed; the
app count (`AppService::plan_count`, also read by the plan change) counts the live `webapp`
typed nodes, so a copy counts before the `copied` hook writes its app row. A lowered version
limit gets **a grace of 30 days**
(migration 0044, `tenants.version_grace_until`, `_days`, `_count`): until the date the version
policy keeps the plan before's version limits, then older versions go at the next save of each
file; the `409 plan_lower_limits` carries `details.versions_kept_days`, the audit entry
`data.versions_kept_until`, and the activity log and the dialog show the date (T-316). The
dialog says when each lower limit acts (T-317). A smaller plan also checks each guest's own
agent limit (`guest_agents`: the most live agents of one guest, read under the hold; Kimi
re-check of PLAN-2 on the run 38 main, finding 1). `updateMember` checks the same limit when a
person becomes a guest (card CORE-3, T-333): with more live agents than a guest may own it is
`409 conflict`, hint `guest_agents_over_limit`, and nothing changes; the server never picks
agents to disable. **Release gate (migration 0044, finding 2):**
a server of the release before PLAN-2 reads the plan before its lock, re-enables agents without
a check and prunes versions without the grace, so while one may run, no change with a lower
limit is safe. Old servers serve the plan route too, so migration 0044 had a trigger that let
them change no plan at all; migration 0054 dropped it (card CORE-3, T-332): the release before
it (run 39, 3ab39b5a) has the lock, the grace and the gate, and its plan change works with and
without the trigger. The server
setting `RUUM_PLAN_DOWNGRADES` (unset: `paused`) refuses every such change with
`409 plan_downgrades_paused`; a change with no lower limit (Personal to Team) still goes through.
The operator sets `on` after the rollout of this release has ended and `paused` before a
rollback to the release before it; no rollback to that release while a grace is active. Later
releases all hold the lock and the grace, so `on` stays safe across their rollouts: from the
release after run 38 the staging chart sets `on` (`server.planDowngrades`, card LIMITS-3,
T-331); a rollback to run 38 keeps it (the chart comes from the deploy controller's image),
which is run 38's own intended state.

## The areas

### 1. Web apps (control plane)

| | |
|---|---|
| Owns | `crates/ruum-core/src/apps/` (`mod`, `deployments`, `archive`, `settings`, `secrets`, `domains`, `approvals`, `check`), `crates/ruum-core/src/usage/` (the trait; each area emits its own meters), `crates/ruum-api/src/routes/apps/` (except `roles.rs`, `apis.rs`, `telemetry.rs`) |
| Implements (OpenAPI) | area `apps` |
| Tables | `apps`, `app_deployments`, `app_secrets`, `app_domains`, `app_approvals`, `tenant_app_settings`, `retired_app_slugs`, `app_purge_progress` (W2S-4) |
| Notes | The provider `ruum.webapp` implements `providers::Provider` (create, copy, trash = suspend, restore, purge = stop and delete images; `copied` makes a preview from the live archive). Manifest validation: the JSON Schema compiled in, plus the provider rules (plan limits, `env` vs `secrets`, one `default` role, one `grants_roles`, binding targets resolvable, `edit` only on databases, `preview_scopes` a subset of `scopes`). Secrets through a `SecretStore` trait (OpenBao KV v2; in-memory for tests). |

### 2. Bindings, roles and APIs

| | |
|---|---|
| Owns | `crates/ruum-core/src/apps/{bindings,roles,apis}.rs`, `crates/ruum-api/src/routes/apps/{roles,apis}.rs` |
| Implements (OpenAPI) | areas `roles`, `apis` |
| Tables | `app_bindings`, `app_role_grants`, `app_api_keys` |
| Contract | `schema.zed`: `app`, `app_role` (`active`), `node#active_role`, `use`, `open_preview`, `app_api_scope` |
| Notes | The deployer check; the tuples of bindings (live and preview principals); active roles follow the live manifest (`app_role#active` and `node#active_role` in one SpiceDB write, S4); database bindings call the app role kinds of step 2 card D-5 (no edits in `crates/ruum-core/src/databases/`). |

### 3. Runtime

| | |
|---|---|
| Owns | `crates/ruum-core/src/runtime/` (the `RuntimeDriver` and `Builder` traits, the in-memory driver and builder, the conformance suites), `crates/ruum-runtime/` (new crate: the Docker driver with the runsc option, the Railpack builder), `crates/ruum-runtime-api/` (new crate and binary: the runtime API, the internal gateway, the scheduler, event delivery) |
| Notes | `RuntimeDriver` models workload kinds `service` and `job` from the start (jobs, the O-4 browser check, builds). Build: static files go to Garage as they are (W-2); `node22` archives go through the builder (Railpack behind the `Builder` trait) inside the sandbox into an OCI image in a local registry. Start, stop, scale to zero (an idle timer in the driver on the laptop), logs to the processor with exact-match secret redaction, health. Workload tokens mounted and renewed. Egress only through the proxy. |

### 4. Gateway

| | |
|---|---|
| Owns | `crates/ruum-gateway/` (new crate, a binary of its own; decision 0006-1), `deploy/dev/caddy/` changes for `*.ruumapps.localhost` and the `/.ruum-report/` route of the platform origin |
| Implements | `contracts/apps/gateway.openapi.yaml`, `user-token.schema.json` |
| Notes | Host to app and deployment lookup (a narrow system lookup with a cache fed by the journal), the `use` and `open_preview` checks (SpiceDB, with a few seconds of cache per visitor and app), the app session (`__Host-ruum_app`, bound to app and environment), the visits (one page each, without a cookie; card CONSENT-1) and their traces, header and cookie cleaning both ways, the user token, static files from Garage, the browser script, the report origin, WebSockets, rate limits, partner API keys, custom domains with certificates from the edge's on-demand TLS (production: Caddy with `tls-ask`, ACME keys only in the `edge` namespace, so the gateway holds no keys, decision 0006-1; the laptop uses Caddy's local CA; run 25 integration, provisional). Scale to zero wakes the app through the driver and holds the request. No tenant keys. |

### 5. Telemetry

| | |
|---|---|
| Owns | `crates/ruum-core/src/telemetry/` (traits, the in-memory store, classes, the pseudonym step, the processor logic), the `telemetry` role of `ruum-server` (`crates/ruum-server/src/telemetry.rs`), `crates/ruum-api/src/routes/apps/telemetry.rs`, `deploy/dev/otel/` (collector config) |
| Implements (OpenAPI) | area `telemetry` |
| Tables | `telemetry_fields`, `telemetry_end_user_day_keys`, `telemetry_shredded_subjects`, `telemetry_raw_holds`, `telemetry_erasure_jobs` (0031; the 0011 `telemetry_end_user_keys` is unused) |
| Notes | The Rust processor (question 4): source authentication, attribute overwrite, the deny-list, classes from `telemetry_fields`, pseudonyms, the raw copy. The logging helpers for Node (`@ruum/log`) and the SDK (`@ruum/app`: checks `Ruum-User`), prepared in `sdk/node/` and vendored until a person publishes them. Error grouping (fingerprints), source maps, the post-deploy check (Playwright on the build host, as a `job` workload). |

### 6. Issues

| | |
|---|---|
| Owns | `crates/ruum-core/src/issues/`, `crates/ruum-api/src/routes/issues/` |
| Implements (OpenAPI) | area `issues` |
| Tables | `issues`, `issue_reports`, `issue_reveal_requests` |
| Notes | The provider `ruum.issue`; template validation (JSON Schema of the template version); mutes that expire; reports from the gateway; receipts; the `reporter_email` deletion. Counts and regressions come from the error stream (O-3). |

### 7. Templates and publication

| | |
|---|---|
| Owns | `crates/ruum-core/src/templates/`, `crates/ruum-core/src/publication/`, `crates/ruum-api/src/routes/templates/`, `crates/ruum-api/src/routes/projects.rs`, `gallery/` (new top-level folder: the bundled gallery templates) |
| Implements (OpenAPI) | areas `templates`, `publication` |
| Tables | `template_setups`, `project_publications` |

### 8. Infrastructure (laptop stack)

| | |
|---|---|
| Owns | `deploy/dev/`, `scripts/dev.sh`, `docs/DEVSTACK.md`, `scripts/buildbox/` (the runsc runtime on the build server) |
| Notes | See "Infrastructure work" below. Every step 3 service is behind the Compose profile `apps` (`dev.sh up --apps`), so step 1 and 2 work does not pay its RAM and disk. |

### 9. MCP and CLI

| | |
|---|---|
| Owns | `crates/ruum-mcp/`, `crates/ruum-cli/` |
| Implements | The 35 tools of `contracts/mcp/tools.yaml` appear by themselves as their operations land (`gen-tools.mjs`); `ruum app create|deploy|status|publish|logs|issues` with `--wait` and stage progress, `ruum template ls|new`. `ruum app deploy <dir>` packs the folder into an archive, uploads it as one file with versions (`<project>/.ruum/<app>.tar.gz`) and calls `createAppDeployment`; MCP-only agents use `source.kind: folder`. Log lines and issue text are untrusted data in every tool result. |

### 10. Web UI

| | |
|---|---|
| Owns | `web/` except `web/src/api/schema.d.ts` |
| Implements | The app page (status, address, deployments with Publish and Rollback, previews, settings, secrets with "enter value" and the preview switch, domains, roles in the share dialog, API keys), the logs and metrics views, telemetry and column classes in the publish approval, the issue list and board, the issue page, "New project from template", the receipt page (`/r#token`), the **report page** (`/report`, the consent step). UX package first (card U-3). |

### 11. Suites (test harness)

| | |
|---|---|
| Owns | `crates/ruum-testkit/` |
| Implements | Isolation and permission cases for the 45 operations (they exist, reported as planned); the fixture seeding (each card seeds what its operations need); the **gateway and runtime API harness** (T-6); a **sandbox suite** (hostile apps and hostile builds: reach the platform database, another tenant's database through the pooler, `postgres` and `template1`, `ruum_mask.pseudonym`, another tenant's app, the metadata endpoint, OpenBao, the Docker socket; send `Ruum-User` from outside; replay a user token at another app or from a preview at the live app; read another app's secrets); a **telemetry privacy suite** (no raw `secret` value is ever stored, also through `console.log(process.env)`; no raw `personal` value reaches a reader without a report choice; metric labels with personal values are dropped; forged `ruum.*` attributes are overwritten); mutations for each rule. |

## Infrastructure work (laptop stack)

1. **The app gateway** as a compose service built from `crates/ruum-gateway` (or `cargo run -p
   ruum-gateway` beside the server), with Caddy's `*.ruumapps.localhost` block proxying to it
   (today it answers `503 not built yet`; backlog T-241) and the platform origin's
   `/.ruum-report/` route (built in run 30 with U-4b, T-238). The
   runtime API binary listens on the app networks as `ruum.internal`.
2. **The runtime on the laptop**: the Docker driver talks to the Docker engine through a
   **socket proxy** that allows only container, image and network calls under the label
   `ruum.app` (never the raw socket in the server). One Docker network per tenant app,
   `internal: true`, with the runtime API, the egress proxy and the database pooler attached.
   Optional: the `runsc` runtime (gVisor) where the host is Linux (the build server);
   `dev.sh env` prints `RUUM_RUNTIME_DRIVER=docker|runsc`.
3. **A local OCI registry** (`registry:2` on 127.0.0.1:5001) with a size cap, and the builder
   (Railpack with rootless BuildKit in a sandbox container), with a BuildKit cache limit and the
   pruning of images labelled `ruum.app` and of expired previews. The disk filled once from agent
   builds.
4. **The egress proxy**: a small Rust CONNECT proxy (question 5): identifies the app by its
   network, resolves the host, refuses private, link-local, metadata (169.254.169.254, fd00::/8)
   and platform ranges, **connects to the checked IP** (no DNS rebinding), checks `egress.allow`,
   counts bytes and logs host, port, bytes and status (never paths or query strings). Behind an
   `EgressPolicy` trait with an in-memory conformance suite; Envoy stays possible for production.
5. **Telemetry stack**: the processor role of `ruum-server`, the OpenTelemetry Collector plus
   Loki, Mimir (or Prometheus on the laptop) and Tempo; the single-container `grafana/otel-lgtm`
   image is enough on the laptop (with its pinned version), with multi-tenancy headers.
6. **OpenBao KV v2** for app secrets (OpenBao already runs in dev mode on the laptop; secrets of
   the laptop are lost on restart, which is fine for dev; `dev.sh seed` sets the fixture's).
7. **App events** need no new system: they are rows in the platform's Postgres (decision 0011-4). The
   unused NATS is out of staging and of the laptop stack (card OPS-10, run 44; its empty volume: O-90).
8. **A headless browser** for the post-deploy check: Playwright's Chromium (the build server has
   it for `e2e_browser.sh`).
9. **A database pooler** (PgBouncer or pgcat) in front of the data cluster on the app networks.
10. **CI**: a job that runs the sandbox suite with the Docker driver (GitHub's runners have
    Docker; runsc can be installed there too; a skip fails in CI), the T-6 harness, `redocly lint`
    for `contracts/apps/*.openapi.yaml`, `ajv` for every manifest's and token's `examples`.
11. **Staging**: gVisor runtime class, Cilium policies, Knative or KEDA scale to zero; not before
    the staging step (decision 5 needs a person for the Hetzner account).

## Fixtures

`crates/ruum-testkit/src/fixtures.rs` has the IDs now (placeholders until seeded): in each tenant
the app `<prefix>-planner` (W) in `Projects`, its live deployment, an `approver` grant to
`guest_view`, a custom domain, a partner API key, a pending publish request of `agent` (seeded
through the store: its `view` scope cannot publish through the API), a trace; the `report` issue
`<prefix>-bug` (I) with a receipt token; the project template `<prefix>-kit` (K) whose setup makes a
database and an app, and the setup that made `<prefix>-from-kit`. Both fixture tenants have the
platform admin's approval of public apps and custom domains (so the permission rules test the
positive case). The seeded W has one live deployment with the roles `member` (default) and
`approver`, the secrets `STRIPE_KEY` (entered) and `SESSION_KEY` (generated), the external API
`orders` (`orders.read`, `orders.write`; `preview_scopes: [orders.read]`) and a binding `db` with
role `edit` on D.

## Step 2 cards this step waits for (review RC-8)

Everything in step 3 that touches a database waits on step 2. On `main`, Q-2 is not merged, and
A-2, D-2 and D-3 have not started.

| Step 3 needs | Step 2 card | Waits for | Used by |
|---|---|---|---|
| `schema_only` branches for previews | **D-3a** (proposed split of D-3: `schema_only` branches; after D-1, A-1, C-2; no masking, so no Q-2) | D-1, A-1, C-2 | W-2 (database bindings), L-2, M3 |
| `masked` branches for previews | **D-3b** (the masked part of D-3, and the `database.branch_created` journal entry that D-3a leaves out) | Q-2 | previews with real-shaped data |
| migrations at publish | D-2 | A-2 | W-3a |
| the app role kinds of a binding | **D-5** (proposed: "app role kinds of a binding", `RoleRef` with a binding key, decision 0004-32, in `crates/ruum-core/src/databases/`) | D-1 | B-1 |

The split of D-3 and the new D-5 are proposals to the step 2 planner (step 2 card changes, not
part of 0011). Until D-3a lands, a preview with a database binding fails at stage `bindings` with
`conflict`, hint `database_branches_not_ready`; until D-3b lands, previews bind `schema_only`
branches (migrations plus the manifest's seed data), which is already "a branch" under decision
30.

## Milestones (review RC-8)

| Milestone | What works | Cards | Benchmark task |
|---|---|---|---|
| **M1 static** | a static app live, deployed over MCP with `source.kind: folder` | W-1, W-2 (static), W-3a (publish without migrations), G-1a, B-2, M-2a | "deploy a static site over MCP" |
| **M2 node** | a `node22` app without a database, live, with logs | R-1, R-2a, R-2b, G-1b, R-3, O-1a, O-1b, O-2 | "deploy a Node app and read its error log" |
| **M3 data** | the template "web app + Postgres + sign-in" with a preview and a publish | D-3a, D-2, D-5, B-1, W-3b, L-1, L-2 | "start from the template, add a column, publish" |
| **M4 reports** | the report widget, issues, receipts | O-3, X-1, X-2, G-2, G-4, U-4 (report page) | "file a report and fix the issue" |

## Task cards

IDs: `C` contract, `S` spike, `I` infrastructure, `W` web apps (control plane), `B` bindings, roles
and APIs, `R` runtime, `G` gateway, `O` observability (telemetry), `X` issues, `L` templates, `V`
public projects, `M` MCP and CLI, `U` UI, `T` tests. Numbers continue the step 2 numbers where
the letter is shared (C, S, I, M, U, T, D). "After" lists the cards that must be merged first.
Every card that builds an operation also removes its planned mark and its `PLANNED_OPERATIONS`
entry, regenerates `tools.json`, and seeds its fixture fields (not listed again under "May
change"). Every card emits its own meters through `UsageSink`.

```markdown
ID:          C-3
Goal:        Review and freeze the step 3 contracts (this draft, revised after the panel).
Contracts:   contracts/manifests/{app,template,issue,telemetry-privacy}.schema.json,
             contracts/apps/*, the tags apps, issues, templates of openapi.yaml, schema.zed,
             mcp/tools.yaml, migrations/0011_apps.sql, the step 3 event schemas.
May change:  those files and the generated files; crates/ruum-testkit/ (the lists, the fixture
             fields, standard requests, isolation cases, permission rules, permission_matrix.md);
             crates/ruum-mcp/tests/content_trust.rs (UNTRUSTED_FIELDS); .gitleaks.toml;
             docs/STEP3.md; docs/decisions/0006-step3-spec.md.
Must not:    product code.
Done when:   the architect panel accepts (two reviewers, one with the security lens); redocly
             (openapi.yaml and contracts/apps/*.openapi.yaml), zed validate, oasdiff (0 errors),
             the migration applies on a scratch database, ajv for the manifest, token and event
             examples; cargo test --workspace and RUUM_REQUIRE_IMPLEMENTED=1 cargo test -p
             ruum-testkit (memory and postgres) pass; the open questions of panel/step3-open.md
             have a provisional answer in 0006. The freeze allows the additive contract needs of
             U-3 until U-3 is accepted (a named exception to "frozen", review RC-14).
After:       none
Out of scope: building anything.
```

```markdown
ID:          C-4
Goal:        The platform admin console contract (contracts/admin/): approve public apps and
             custom domains per tenant (decision 22), block and unblock apps.
Contracts:   contracts/admin/ (new), tenant_app_settings.*_approved_by.
May change:  contracts/admin/, docs/STEP3.md, 0006.
Done when:   the panel accepts; admins sign in through their own Zitadel organisation with
             passkeys only, on an origin apart from ruum.space; who the admins are is the
             person's decision (0006 brief).
After:       C-3. Before any public app, custom domain or V-1.
```

```markdown
ID:          S-2
Goal:        Spike: the sandbox, the builder and the gateway on the build server, before R-1 and
             G-1b freeze.
Contracts:   docs/STEP3.md "How an app runs"; contracts/apps/.
May change:  spikes/step3-sandbox/ (scripts and a short README), docs/decisions/0006 (result).
Must not:    crates/, contracts (a contract change the result needs goes to C-3).
Done when:   on the build server, a script shows: (1) a Node app in Docker with runsc (gVisor)
             and in plain Docker with the driver's flags cannot reach the platform Postgres,
             SpiceDB, OpenBao, the metadata address, the Docker socket or another app's network,
             and reaches the internet only through the egress proxy; (2) a small Rust proxy in
             front of it strips an incoming Ruum-User header and the gateway cookies and adds a
             signed one; (3) a cold start from a stopped container answers within 3 s for a small
             Node app (decision 25), with numbers for runsc and plain Docker; (4) a static archive
             served from Garage through the proxy; (5) a hostile package.json (a postinstall that
             calls the metadata address, the platform Postgres and the Docker socket) builds in a
             sandbox (rootless BuildKit with the driver's flags, or the build steps as sandbox
             jobs) and reaches nothing. Points 2 and 4 report first (they unblock G-1a). If a
             point fails, the result names the change; for (5) the fallback is a fixed node22
             recipe (base image, npm ci in a sandbox job, layers appended without a daemon).
After:       none
Out of scope: Kubernetes, Cilium, Knative (staging).
```

```markdown
ID:          T-4
Goal:        Acceptance tests of the 45 step 3 operations, before the code (the standard
             requests, isolation cases and permission rules already exist from C-3, reported as
             planned), and the sandbox and telemetry privacy suites as planned cases.
Contracts:   openapi.yaml tags apps, issues, templates; schema.zed; contracts/apps/.
May change:  crates/ruum-testkit/ (extra cases, the sandbox and telemetry suites),
             crates/ruum-api/tests/acceptance/apps_*.rs, issues_*.rs, templates_*.rs (new).
Must not:    product code, contracts.
Done when:   every operation has at least one extra case beyond the matrix (deployer check,
             the direct 422 and 403 of createAppDeployment, preview on a branch, preview scopes,
             agent publish waits, an approval bound to its archive, secrets never in any answer,
             app role grants and the active flag, telemetry classes, stricter suggestions apply at
             once, an agent cannot raise telemetry_mode or raw_copy_days, slug rules and retired
             slugs, a pending custom domain does not block another tenant, mutes that expire,
             reveal requests, gallery templates); an isolation case: a binding to node:<uuid> of
             another tenant fails like a missing node; an injection case for searchAppLogs q; all
             report planned on main; a person or the panel reviews them (design 18.2).
After:       C-3
Out of scope: the browser check (O-4 brings its own tests); the gateway paths (T-6).
```

```markdown
ID:          T-6
Goal:        Tests before code for the gateway and the runtime API (design 18.2): a black-box
             harness that runs ruum-gateway or ruum-runtime-api against a fake echo app and the
             in-memory core, with planned cases.
Contracts:   contracts/apps/*.
May change:  crates/ruum-testkit/src/gateway/ (new), crates/ruum-testkit/tests/gateway*.rs.
Must not:    product code, contracts.
Done when:   planned cases exist for: header, cookie and Authorization stripping both ways;
             Set-Cookie of ruum names dropped; incoming traceparent replaced; use and
             open_preview; a token per app (aud) and per environment (env); a preview's token
             refused by the live app and by exchangeAppUserToken; replay across the three
             credentials (0006-10); a session of app A refused by app B on a reused host; a
             removed role failing within 5 s; an agent token refused on a live host; the report
             origin (an app script calls the preview, posts include choices, names another visit:
             all refused); receipts; the reserved paths; the internal gateway removes the
             caller's workload token. I-6 runs them in CI.
After:       C-3 (parallel to T-4)
```

```markdown
ID:          I-4
Goal:        The runtime on the laptop: Docker socket proxy, app networks, local registry,
             builder image, egress proxy, database pooler; runsc on the build server; the Compose
             profile apps.
Contracts:   docs/STEP3.md "Infrastructure work" 2 to 4 and 9.
May change:  deploy/dev/, scripts/dev.sh, docs/DEVSTACK.md, scripts/buildbox/ (setup only).
Must not:    crates/ (the egress proxy crate is R-2a's).
Done when:   `dev.sh up --apps` starts the socket proxy, the registry, the egress proxy and the
             pooler; `dev.sh up` without it starts none of them; `dev.sh env` prints
             RUUM_RUNTIME_DRIVER, RUUM_DOCKER_PROXY, RUUM_REGISTRY, RUUM_EGRESS_PROXY,
             RUUM_DB_POOLER; a check script (`scripts/sandbox_check.sh`) runs a hostile container
             on an app network and shows that every forbidden address of R-2a is unreachable; the
             registry has a size cap, the BuildKit cache a limit, and a prune job removes images
             labelled ruum.app of expired previews; the build server has runsc registered (a
             person runs the setup if it needs root, decision 18.9).
After:       S-2
Out of scope: Kubernetes.
```

```markdown
ID:          I-5
Goal:        The telemetry stack on the laptop: OTel Collector and Loki/Mimir/Tempo (or the
             single grafana/otel-lgtm container), with per-tenant headers, in the profile apps.
May change:  deploy/dev/, deploy/dev/otel/ (collector config skeleton), scripts/dev.sh,
             docs/DEVSTACK.md.
Done when:   `dev.sh up --apps` starts it; a test record with a tenant header is readable only
             with that header; `dev.sh env` prints RUUM_OTLP_ENDPOINT and the query URLs.
After:       none
```

```markdown
ID:          I-6
Goal:        The app gateway and the runtime API in the laptop stack (Caddy wiring for
             *.ruumapps.localhost and /.ruum-report/, the ruum.internal name on app networks),
             and CI jobs for the sandbox suite, the T-6 harness and the contract lints of
             contracts/apps.
May change:  deploy/dev/caddy/, deploy/dev/docker-compose.yml, .github/workflows/ci.yml (new
             jobs only), docs/DEVSTACK.md.
Done when:   https://<app>.<tenant>.ruumapps.localhost reaches the gateway; the CI jobs run
             (planned cases pass; a skipped sandbox test fails in CI).
After:       I-4, G-1a
```

```markdown
ID:          I-7
Goal:        Operations: the app action types and runbooks of docs/STEP3.md "Operations" as a
             proposal to the signed policy (never in force without the person), including the
             erasure runbook.
May change:  docs/ops/ (proposal file and runbooks only).
Done when:   the guard review of the ops area accepts the proposal; the person's approval is
             listed as pending in the digest.
After:       W-3a
```

```markdown
ID:          I-8
Goal:        Metering of apps (design 21): store and aggregate the meters of docs/STEP3.md
             "Costs and metering" that the cards emit through UsageSink; fill Usage.apps.
May change:  crates/ruum-core/src/usage/ (the Postgres sink and the aggregation).
Done when:   usage events carry tenant, app, the charged principal (deployer or app) and never a
             visitor; Usage.apps is filled; hard caps stop previews first, then suspend the app
             (over_limit); the cost of measuring stays a counter per app per hour.
After:       W-1 (the trait); then any time
```

```markdown
ID:          W-1
Goal:        The web app provider and the control plane skeleton: createApp, getApp,
             updateAppSettings, listAppDeployments, getAppDeployment (with wait); the module tree
             with 501 stubs for every handler of the tag apps; the UsageSink trait.
Contracts:   openapi.yaml area apps; contracts/manifests/app.schema.json; 0011 (apps,
             app_deployments, tenant_app_settings, retired_app_slugs).
May change:  crates/ruum-core/src/apps/{mod,settings}.rs, the empty files of the other
             submodules, crates/ruum-core/src/usage/ (trait, in-memory sink),
             crates/ruum-api/src/routes/apps/mod.rs, crates/ruum-core/src/services.rs (one line),
             crates/ruum-core/src/providers/ (registering ruum.webapp only).
Done when:   T-4's cases of these operations pass in memory and Postgres; access public refused
             without the tenant approval and for members of a team tenant; an agent cannot raise
             telemetry_mode or raw_copy_days; slug rules, reserved and retired slugs; copy and
             trash hooks of ruum.webapp (copy = new app with a preview, trash = suspended).
After:       C-3
```

```markdown
ID:          W-2
Goal:        Deployments: createAppDeployment (archive from a file node or a folder, unpack,
             validate and bindings before the 202, the stages with machine-readable errors,
             previews with expiry and draft supersession), the image stage for static (archive to
             Garage, content-addressed), through the RuntimeDriver trait.
May change:  crates/ruum-core/src/apps/{deployments,archive}.rs, routes/apps/deployments.rs.
Done when:   T-4's deployment cases pass with the in-memory driver; a bad manifest is a direct 422
             with a pointer, a refused binding a direct 403; zip and tar slip, links, device files
             and archive bombs are refused (hostile tests); a folder source records its file
             versions; a static preview works end to end with the in-memory driver; a preview
             binds a branch (with D-3a) and caps other bindings at view.
After:       W-1, R-1, B-1 (database bindings: D-3a; static previews need neither)
```

```markdown
ID:          W-3a
Goal:        Publish and roll back: publishAppDeployment for people, restoreVersion of an app
             version (people; the agent's 403 names the deployment), app_release_v1 versions,
             migrations at publish (decision 19).
May change:  crates/ruum-core/src/apps/deployments.rs (publish part), routes/apps/deployments.rs,
             crates/ruum-api/src/routes/versions.rs (the app branch of restoreVersion only).
Done when:   a failed migration leaves the live deployment and the database as they were; a
             rollback across a migration needs force; static publishes work before D-2 (no
             migrations).
After:       W-2 (migrations: D-2)
```

```markdown
ID:          W-3b
Goal:        The approvals of agents' publishes: listAppApprovals, getAppApproval (with wait),
             decideAppApproval (telemetry fields and column classes), the binding of an approval
             to the archive, the manifest and the resolved bindings; one decision covers the D-2
             migration approvals.
May change:  crates/ruum-core/src/apps/approvals.rs, routes/apps/approvals.rs.
Done when:   an agent's publish answers 202 and runs only with an approved approval_id, once,
             within 15 minutes, by the agent that asked; a publish that resolves anything else
             fails (approval_stale); the decider needs manage on every changed database;
             mutations for "an agent publishes without approval", "an approval is used twice"
             and "an approval is used for another archive".
After:       W-3a
```

```markdown
ID:          W-3c
Goal:        The automatic rollback on server-side signals (the gateway's 5xx, crashes, health).
May change:  crates/ruum-core/src/apps/rollback.rs (new).
Done when:   it fires on a scripted burst of 5xx; it never fires on browser events (a forged
             error burst through /.ruum/v1/telemetry changes nothing); it writes app.rolled_back
             with the app as actor and opens an issue.
             Built (run 31, migration 0040): "Automatic rollback as built (W-3c, run
             31)" under "Deploy, publish, roll back"; the contract text is W3C-1.
After:       W-3a, O-2, X-1, G-1b
```

```markdown
ID:          W-4
Goal:        Secrets: listAppSecrets, setAppSecret (value and the preview flag), rotateAppSecret;
             the SecretStore trait (OpenBao KV v2 and in-memory); generated secrets on deploy;
             scheduled rotation; the secret list that the log shipper redacts.
May change:  crates/ruum-core/src/apps/secrets.rs, routes/apps/secrets.rs.
Done when:   no answer, log line, journal entry, audit entry, export, log store record, raw copy,
             build log or stage message holds a value (a test greps every output of the suites
             for the fixture values, including console.log(process.env) in a fixture app);
             previews get an entered secret only when a user turned on its preview flag; builds
             get no secrets; the running app gets the values at start.
After:       W-1, R-1
```

```markdown
ID:          W-5
Goal:        Custom domains: listAppDomains, addAppDomain, removeAppDomain; DNS (TXT) checks;
             certificates from the edge's on-demand TLS (production: Caddy with `tls-ask`,
             ACME keys only in the `edge` namespace, never in the gateway), Caddy's local CA on
             the laptop.
May change:  crates/ruum-core/src/apps/domains.rs, routes/apps/domains.rs,
             crates/ruum-gateway/src/domains.rs (made empty by G-1a).
Done when:   a host under a Ruum domain or an active host of another tenant is refused (409, no
             tenant named); a pending host of another tenant does not block (the TXT proof
             decides; pending rows expire after 7 days); without the approval 403
             custom_domains_not_allowed; the gateway serves an active domain.
After:       W-1, G-1a, C-4
```

W-5 is built (run 27, migration 0038), behind `apps.customDomains.enabled` (off on staging until
the person creates the DNS records; `deploy/staging/README.md` "Custom domains"). As built: the TXT
proof and the CNAME to the edge are re-checked; the newest fresh proof decides a host (at most 15
minutes old, and no newer unanswered attempt) for `tls_ask` and activation; an active domain is a
sign-in target (`app_host`) only while its last answered re-check saw both records and is at most
48 hours old, and goes back to `pending_dns` after 3 days without an answered re-check or at once
when the CNAME moves; at most 20 domains per app; the gateway lookup through
`ruum_app_domain_lookup` (`RUUM_GATEWAY_CUSTOM_DOMAINS`); a partner key is refused on a custom
domain. Numbers: backlog P-191; residual DNS risks: T-208; a revoked approval does not stop active
domains (P-189).

```markdown
ID:          B-1
Goal:        Bindings: resolution of paths and IDs at deploy time, the deployer check, the tuples
             of live and preview principals, app_bindings, preview scopes, the end of bindings.
May change:  crates/ruum-core/src/apps/bindings.rs (database bindings call D-5; no edits in
             crates/ruum-core/src/databases/).
Done when:   a deployer without the role is refused (binding_not_allowed); an agent's binding is
             checked against its user's right ∩ scope; a file binding with edit is refused; a
             preview gets only preview_scopes; a dropped binding removes its tuple and writes
             app.binding_revoked; a preview never gets a live database; sandbox cases: another
             tenant's database with the app's own credentials, postgres and template1, and
             ruum_mask.pseudonym all fail; mutations for each rule.
After:       C-3, W-1 (database bindings: D-5)
```

```markdown
ID:          B-2
Goal:        App roles: listAppRoles, listAppRoleGrants, addAppRoleGrant, removeAppRoleGrant;
             the active flag follows the live manifest; the gateway's roles claim.
May change:  crates/ruum-core/src/apps/roles.rs, routes/apps/roles.rs.
Done when:   a role removed by a new version keeps its grants and gives nothing (neither use nor
             grant); a rollback makes it active again; the two tuples are one SpiceDB write; a
             grants_roles holder grants; the default role is given to viewers without an
             explicit role; listAppSelfUsers?role=<default> is paginated and has a cost test.
After:       W-1
```

```markdown
ID:          B-3
Goal:        APIs between apps: API bindings and scopes (app_api_scope), preview scopes, the
             internal gateway headers and the delegation chain (with G-3), partner API keys
             (listAppApiKeys, createAppApiKey, revokeAppApiKey).
May change:  crates/ruum-core/src/apps/apis.rs, routes/apps/apis.rs.
Done when:   a call without a binding is refused at the network and at the gateway; a chain
             longer than 3 hops is refused; a partner key works only for its API, scopes and
             rate; a revoked key stops within seconds; keys have at least 128 random bits.
After:       B-1, G-3
```

B-3 is split (run 26): **B-3a** (partner API keys at the edge) is built (migration 0034); **B-3b**
(API bindings, scopes, the internal gateway headers and the chain) waits for G-3.

```markdown
ID:          R-1
Goal:        The RuntimeDriver trait (workload kinds service and job), the Builder trait, the
             in-memory driver and builder, and the conformance suites.
May change:  crates/ruum-core/src/runtime/.
Done when:   the suite covers build, start, stop, scale to zero and wake, run-to-completion jobs,
             logs, health, limits and the network rules as observable by the driver; the
             in-memory driver passes; a skipped case fails when CI is set.
After:       C-3
```

```markdown
ID:          R-2a
Goal:        The Docker driver (crates/ruum-runtime) with runsc as a runtime option, the egress
             proxy (a Rust CONNECT proxy behind EgressPolicy), and the hostile sandbox suite.
May change:  crates/ruum-runtime/ (new crate), crates/ruum-egress/ (new crate); new dependencies
             need the person's approval (a Docker API client such as bollard).
Done when:   the driver passes the conformance suite on the build server with plain Docker and
             with runsc (two runs); the sandbox suite passes (every forbidden address
             unreachable; no privilege; read-only root); the proxy refuses private and metadata
             ranges after resolution, connects to the checked IP and logs no paths; mutations
             that remove each driver flag fail a test.
After:       R-1, I-4, S-2
```

```markdown
ID:          R-2b
Goal:        The Railpack builder behind the Builder trait; builds run in the sandbox (rule 1).
May change:  crates/ruum-runtime/src/builder/ (new dependency: Railpack, a binary; the person
             approves it, 0006 brief).
Done when:   a node22 archive becomes an image in the local registry; a hostile build (a
             postinstall that tries the forbidden addresses of R-2a) reaches nothing; a build has
             no secrets and no bindings; the registry credential pushes once to its own
             repository; build minutes are emitted.
After:       R-2a
```

```markdown
ID:          R-3
Goal:        The runtime API binary (crates/ruum-runtime-api): getAppSelf, listAppSelfUsers,
             exchangeAppUserToken (the delegated token), readBoundContent, listBoundChildren,
             publishAppEvent; workload tokens; the module tree for G-3, R-5, R-6.
May change:  crates/ruum-runtime-api/ (new crate).
Done when:   contracts/apps/runtime.openapi.yaml is served; an app token is refused by the REST
             API and an API token by the runtime API; the exchange gives the user's right ∩ the
             binding and refuses a token whose aud or env does not match the caller, or whose
             actor is not user or agent without delegate; the delegated token follows
             delegated-token.schema.json.
After:       R-1, B-1
```

```markdown
ID:          R-4
Goal:        The python3.13 runtime (decision 20, "then Python").
May change:  crates/ruum-runtime/ (builder), the manifest provider rule that accepts it.
Done when:   a Python app passes the deployment cases; app.schema.json already lists it.
After:       R-2b
Note:        First concrete demand (2026-12-22): the owner of an existing Python 3.12 server asked
             whether it can run here. Proposed split into LR-8 to LR-12:
             docs/design-proposals/2026-12-22-long-running-apps.md.
```

```markdown
ID:          R-5
Goal:        The scheduler of jobs (decision 21): calls the job path through the internal gateway
             with an app-actor user token.
May change:  crates/ruum-runtime-api/src/scheduler.rs.
Done when:   T-6 cases: one run at a time, the timeout, skipped runs while a run goes on or the
             app is suspended, previews run no jobs.
After:       R-3
As built:    run 41, "Scheduled jobs as built". The lease, the due times and the token are in the
             core (crates/ruum-core/src/apps/jobs/): the runtime API has no database and no key.
```

```markdown
ID:          R-6
Goal:        Event delivery to subscribers (design 9.10): at least once, retries, dead letters,
             replay (rows in Postgres, decision 0011-4), and Ruum's own node events for a binding's
             scope. Split into cards R-6a1 to R-6g:
             docs/design-proposals/2026-12-22-app-events.md. Built: R-6a1 (the contract),
             R-6a2 (the texts), R-6b1 (the store) and R-6b2 (the subscriptions follow the live
             version and its bindings); no event is accepted or delivered yet.
May change:  crates/ruum-runtime-api/src/events.rs.
Done when:   a subscriber gets every event at least once; a failing path goes to the dead-letter
             queue after the retries; replay works; an app receives only events of its bindings.
After:       R-3, B-3
```

```markdown
ID:          G-1a
Goal:        The app gateway without the sandbox: host lookup (narrow system lookup, cache fed by
             the journal), app session and sign-in bound to app and environment, visits, the use
             and open_preview checks, header and cookie cleaning both ways, the Ruum-User token
             (preview audience), static files from Garage, previews; the module tree.
May change:  crates/ruum-gateway/ (new crate), crates/ruum-core/src/identity/ (an app audience
             for the code flow, agreed with the identity area).
Done when:   T-6's cases of these rules pass; a request without use never reaches the app; a
             token for app A is refused by app B's SDK, a preview's token by the live app; a
             removed role stops working within 5 s; an agent token is refused on a live host; an
             app's Set-Cookie with an empty cookie name (`=ruum_app=x`) or without `=` is
             refused (dropped), because a browser sends it back as the pair in its value.
After:       C-3, T-6, S-2 points 2 and 4
```

```markdown
ID:          G-1b
Goal:        The gateway in front of sandboxes: proxy to the runtime, WebSockets, scale-to-zero
             wake and hold, status pages.
May change:  crates/ruum-gateway/src/proxy.rs.
Done when:   T-6's proxy cases pass; a cold start is held and answered; WebSockets pass the
             same check.
After:       G-1a, R-2a
```

```markdown
ID:          G-2
Goal:        The browser script and frontend telemetry (/.ruum/v1/script.js, /telemetry):
             privacy mode by default, full mode by setting; the report widget button.
May change:  crates/ruum-gateway/src/telemetry.rs, gateway/browser/ (the script source, built
             to one file).
Done when:   in privacy mode no query string, IP, cookie, body or form value leaves the browser
             or the gateway (a test inspects the stored records); a platform app refuses a batch
             without a session; body values for visit, app or tenant are ignored; events are rate
             limited.
After:       G-1a, O-1a
```

```markdown
ID:          G-3
Goal:        The internal gateway for app-to-app calls (in ruum-runtime-api) and partner keys at
             the edge (in ruum-gateway).
May change:  crates/ruum-runtime-api/src/internal.rs, crates/ruum-gateway/src/check.rs (partner
             keys only, agreed with G-1a).
Done when:   with B-3's cases; the caller's Authorization never reaches the called app.
After:       G-1a, R-3
```

```markdown
ID:          G-4
Goal:        Reports on the report origin: the handoff, createReportSession, the preview and
             createAppReport (the visit's records by the visit-to-trace map, the choices, the raw
             copy hold, the receipt token).
May change:  crates/ruum-gateway/src/reports.rs.
Done when:   T-6's report cases pass: an app script cannot read the preview, post choices or get
             a code; only the visitor's own records are offered; include works only with a raw
             copy and only into the issue; non-members get a receipt token once; public apps are
             rate limited.
             Also (run 25b): signed-in browser batches go through `ingest_visit`, so they keep a
             raw copy (backlog T-168), but only after the erasure job marks every app of the
             tenant, not only apps with keys (T-183, Kimi finding on O-3b).
             Also (run 26): before G-4 calls `file_report`, a reopen with no raw copy keeps the
             reporter e-mail deletion date, and report rows, revealed values and the reveal
             mail have redacted `Debug` (T-200, Kimi findings on X-2).
             Built (run 29, with T-168, T-183 and T-200): "Reports as built (G-4, run 29)"
             under "Issues and reports"; the report widget stays off until U-4b.
             U-4b is built in run 30; the widget stays off (P-204).
After:       G-1a, O-3, X-2
```

```markdown
ID:          O-1a
Goal:        Telemetry traits, the in-memory store, the classes, the deny-list, the privacy suite.
May change:  crates/ruum-core/src/telemetry/.
Done when:   the telemetry privacy suite passes in memory for logs, metrics and traces: no raw
             secret is stored, deny-listed names are secret, a stricter suggestion applies at
             once, personal values are pseudonyms, unclassified is personal, personal metric
             labels are dropped; mutations for each.
After:       C-3, Q-4 (step 2: tenant keys)
```

```markdown
ID:          O-1b
Goal:        The processor (question 4) as the telemetry role of ruum-server: source
             authentication, attribute overwrite, the storage tenant from the identity; the
             collector config.
May change:  crates/ruum-server/src/telemetry.rs (new), crates/ruum-core/src/telemetry/
             (processor part), deploy/dev/otel/. New dependencies (OTLP protobuf, tonic): the
             person approves them (0006 brief).
Done when:   hostile cases: an app that sends another app's or tenant's ruum.* attributes, or a
             preview that claims live, writes only into its own store as itself; the storage
             tenant comes only from the identity.
After:       O-1a, I-5
```

```markdown
ID:          O-2
Goal:        Telemetry classes and reads: listAppTelemetryFields, confirmAppTelemetryFields,
             computeAppPseudonym, searchAppLogs, getAppMetrics, getAppTrace,
             compareAppDeployment; telemetry-privacy.yaml from the archive.
May change:  crates/ruum-core/src/telemetry/{classes,query}.rs, routes/apps/telemetry.rs.
Done when:   T-4's telemetry cases pass; log answers carry content_trust untrusted; filters are
             escaped (the injection case); a trace shows another app's spans only with edit on
             that app.
After:       O-1b, W-2
```

```markdown
ID:          O-3
Goal:        Errors and the raw copy: fingerprints, error groups into issues (with X-1),
             regressions, the cap on browser fingerprints, source maps, the per-end-user keys,
             crypto-shredding and the erasure job.
May change:  crates/ruum-core/src/telemetry/{errors,raw_copy,erasure}.rs.
Done when:   one fingerprint makes one issue and counts; a closed error issue reopens as
             regressed; more than 20 new browser fingerprints in an hour group under one parent;
             a deleted end-user key makes every raw value of theirs unreadable (test); a removed
             member's keys are shredded in every app of the tenant; source-mapped frames.
After:       O-1b, X-1
```

O-3 is built: O-3b in run 25b, **O-3a** (errors into issues) in run 27 (migrations 0035 and 0036;
"Issues and reports" has the as-built rules).

```markdown
ID:          O-4
Goal:        The post-deploy browser check (design 9.6 level 1) as the stage check of a
             deployment, run as a job workload.
May change:  crates/ruum-core/src/apps/check.rs, the headless browser runner.
Done when:   a preview with a console error, a failing request or a 500 reports them in
             AppDeployment.check with a stage error; new issues are linked; check minutes are
             emitted.
After:       W-2, O-1a
```

```markdown
ID:          O-5
Goal:        Logging helpers and the SDK for Node (`@ruum/log`, `@ruum/app`): message templates
             with named fields, the lint rule that blocks secret fields in log calls, the
             Ruum-User check; a dev mode with a local signing key and JWKS.
May change:  sdk/node/ (new folder).
Done when:   the SDK checks iss, aud, typ, env and exp against RUUM_ISSUER, RUUM_AUDIENCE and
             RUUM_ENV, refuses another app's and a preview's token, and accepts a token with an
             extra claim (an unknown actor was accepted too; since card APP-KEYS it is refused
             unless the app sets `allowUnknownActors`); the lint rule finds a secret field in a
             log call.
             Publishing to npm is a person's step.
After:       G-1a
```

```markdown
ID:          X-1
Goal:        Issues: the provider ruum.issue, createIssue (comment), listIssues, getIssue,
             updateIssue, listIssueEvents; template validation; mutes that expire.
May change:  crates/ruum-core/src/issues/, crates/ruum-api/src/routes/issues/.
Done when:   T-4's issue cases pass; a commenter files but sets no assignee, status or links;
             filing is rate limited per principal; a mute longer than 30 days is refused; manual
             reopen works.
After:       C-3, L-1 (the gallery issue templates)
```

```markdown
ID:          X-2
Goal:        Reports, receipts and reveal requests: createIssueRevealRequest,
             resolveIssueReceipt, decideIssueReveal (actor issue_receipt); the hold and its end;
             the reporter_email deletion.
May change:  crates/ruum-core/src/issues/{reports,reveal}.rs, routes/issues/receipts.rs.
Done when:   a refused field cannot be asked again; an allowed field is decrypted only into the
             issue; agents see the pseudonym of a revealed value; the hold ends at close or after
             30 days; reporter_email goes 30 days after close; receipt tokens are stored as
             hashes.
After:       X-1, O-3
```

X-2 is built (run 26, migration 0033). G-4 fills `issue_reports.raw_records` from the visit map
and the member reporter path (backlog T-188).

```markdown
ID:          L-1
Goal:        Templates: listTemplates, getTemplate, createTemplate, the gallery folder with the
             first templates (web app + Postgres + sign-in, static site, internal tool; bug,
             feature, question, error), loaded through TemplateSource; the default AGENTS.md and
             an app.yaml reference generated from the schema descriptions.
May change:  crates/ruum-core/src/templates/, routes/templates/, gallery/.
Done when:   createTemplate never copies full data, secrets, sessions, logs or report
             attachments; gallery templates are readable by every signed-in principal and never
             a node of another tenant.
After:       C-3
```

```markdown
ID:          L-2
Goal:        instantiateTemplate and getTemplateSetup (with wait): the setup steps and role
             placeholders.
May change:  crates/ruum-core/src/templates/setup.rs.
Done when:   "web app + Postgres + sign-in" makes a database, an app with a ready preview and
             issue templates in one call; guests need guests_create_resources; an agent can do
             it within its scope (the agent benchmark's M3 task): max_role edit for a template
             without a database, manage for one with a database step, whose migrations also
             need the user's write_live grant and a person's approval while the setup waits
             (L2-D9, provisional, run 25).
After:       L-1, W-2, R-2b, D-1, D-3a, D-2 (step 2)
```

```markdown
ID:          V-1
Goal:        Public projects: getProjectPublication, updateProjectPublication, the anonymous
             read paths (repo reads come with step 4; database: a public schema through
             queryDatabase for anonymous callers, an additive contract change).
May change:  crates/ruum-core/src/publication/, routes/projects.rs.
Done when:   only chosen items get the tuples; personal columns are hidden markers for the
             public; issues are published without report attachments; public queries are rate
             limited and cached.
After:       restricted folders (decision 8), W-1, C-4; the narrower V-1a (items without
             children only, decision 0009-10) does not wait for restricted folders
```

V-1a is built (run 27, migration 0039) for app items; the two findings of run 26 (T-199) are
closed. V-1b (run 31, no new migration) adds database public schemas via the non-inheriting
`public_schema_reader` relation and `queryPublicDatabase`. The rest of V-1 (folders, issues,
repos) waits for restricted folders.

```markdown
ID:          M-2a
Goal:        The CLI for the static and node path: ruum app create|deploy|status|publish|logs
             with --wait and stage progress; the MCP smoke test of M1 (the tools appear by
             themselves as operations land).
May change:  crates/ruum-cli/, crates/ruum-mcp/tests/.
Done when:   the M1 benchmark task passes over MCP with source.kind folder; ruum app deploy
             keeps one archive file with versions per app.
After:       W-2, W-3a
```

M-2a is built (run 27): `ruum app create|deploy|status|publish|logs` (`crates/ruum-cli/README.md`).
`deploy` packs a folder into one `.ruum/<slug>.tar.gz` with versions and skips `.env` and `.env.*`
(it says so on stderr); a person's `publish` asks on a terminal and needs `--yes` in scripts; an
agent's publish waits for the approval (exit code 6); `logs --follow` polls every 5 s.

```markdown
ID:          M-2b
Goal:        The full agent benchmark of step 3 over MCP and the remaining CLI commands (issues,
             templates).
May change:  crates/ruum-cli/, crates/ruum-mcp/, bench/agent/.
Done when:   the benchmark tasks of M1 to M4 pass over MCP against the laptop stack.
After:       M-2a, O-2, X-1, L-2
```

```markdown
ID:          U-3
Goal:        The UX package of step 3 (design 18.4.1): journeys (deploy a preview, publish,
             roll back, give an app role, read an error, file and follow a report on the report
             page, start from a template), wireframes, the copy of every new state, contract
             needs.
May change:  docs/ux/apps/ (new).
Done when:   the UX review panel accepts; contract needs are filed for C-3 (additive, within the
             named exception of the freeze).
After:       none
```

```markdown
ID:          U-4
Goal:        The web UI of step 3 (see the area), including the report page.
May change:  web/.
Done when:   the UX review panel accepts the screens; axe and visual snapshots pass.
After:       U-3 and the operations each screen needs
```

U-4 is split (run 25 planner): **U-4a** (issues: list, board, issue page, create dialog, the app's
Issues tab) is built in run 27; its 140 Estonian messages were reviewed by Astra on 2026-12-11
(backlog P-192). **U-4c** (the screens of W-5, B-3a, D-4, L-2, the publication checklist and the
app approval view with `force`, T-207, and the rest of P-132) is built in run 28, web only; its
new Estonian messages are `machine` (backlog P-200). **U-4b** (report and receipt pages, the
`/.ruum-report/` route T-238) is built in run 30 from an outside draft; see "Report pages as built
(U-4b, run 30)" under "Issues and reports"; its 122 new Estonian messages are `machine` (P-205).

```markdown
ID:          T-5
Goal:        Harden step 3: the sandbox and telemetry suites strict, the mutation check
             (including one mutation per system lookup), two security reviewers (sandbox and
             privacy lenses), load test of the gateway, the agent benchmark with app tasks,
             synthetic users on the app pages and the report page.
After:       the build cards
```

## Order

1. **Specify** (now): C-3 review; S-2, U-3 in parallel; T-4 and T-6 after C-3; C-4 after C-3.
2. **Foundations** in parallel: R-1, O-1a, I-4 (after S-2), I-5, W-1, L-1.
3. **M1 static**: W-2 (static), G-1a (after S-2 points 2 and 4), B-2, W-3a (no migrations),
   M-2a. Static apps ship here, before the sandbox: the first usable step.
4. **M2 node**: R-2a, R-2b, G-1b, R-3, O-1b, O-2, O-4, W-4, I-6, W-3b, O-5.
5. **M3 data** (waits for step 2: D-3a, D-2, D-5): B-1 database bindings, W-2 database
   previews, L-2, W-3c (after O-2 and X-1).
6. **M4 reports and more**: X-1, O-3, X-2, G-2, G-4, W-5 (after C-4), B-3, G-3, R-5, R-6, R-4.
7. **Clients**: M-2b and U-4 as their operations land; I-7, I-8.
8. **Harden**: T-5.
9. **Later**: V-1 after restricted folders and C-4; V-1a (items without children) before them
   (decision 0009-10).

After run 24 (decision 0009-9), the rest of step 3 goes on without waiting for the person: M4
issues and reports, template setup, custom domains, app API keys, project publication as far as
V-1a allows, and database restore points.

Choices of the step 3 planner and of run 25 (provisional; `docs/digests/2026-12-08-run25.md`
lists them for the person):

- **Card splits**: O-3 into O-3a (errors into issues) and O-3b (raw copy, per-end-user keys,
  erasure); B-3 into B-3a (partner API keys at the edge) and B-3b (API bindings, with G-3); U-4
  into U-4a (issues), U-4b (report and receipt pages) and U-4c (the screens of W-5, B-3a, D-4,
  L-2). W-2's database previews got two more cards: W-2d (preview migrations on the database
  branch, merged in run 25) and W-3a-m (migrations at publish).
- **W-2d runs preview migrations only**: a preview applies its `app.yaml` migrations on its
  database branch (stage `migrations`); a publish of a deployment with migrations answers `409`
  with hint `migrations_not_ready` until W-3a-m. If migration N fails, 1 to N-1 stay applied on
  the branch; W-3a-m decides that case for live databases (backlog P-175).
- **X-1**: `listIssueEvents` answers an empty page for an issue without a fingerprint or app
  link and reads occurrences through the `IssueEvents` trait that O-3a implements; filing
  limits count per process (backlog T-167); a guest with `comment` may file (backlog P-176).
- **G-2's report widget button stays hidden** (a server switch, default off) until G-4 serves
  the handoff.
- **L-2**: a failed step ends the setup as `failed` and keeps what earlier steps made (no
  rollback; the person can trash the project); a restart fails a running setup, never resumes it
  (the sweep after 30 minutes); agents need a `manage` scope for a template with a database
  step (L2-D9, backlog P-173); the project folder has no node type yet (L2-D7, backlog P-174,
  against design 2.1).
- **D-4 ships without point-in-time restore** (STEP2 card D-4).
- **Custom domains (W-5)** take their certificates from the edge's on-demand TLS, not from ACME
  in the gateway (see W-5 and G-1).

Choices of run 25b (O-3b and G-2; provisional, `docs/digests/2026-12-08-run25b.md`):

- **O-3b**: keys per end user, visit and UTC day under a separate tenant key purpose
  `telemetry-raw`; holds per report (`hold_raw_copy` with `ReportVisit`, `None` releases);
  the envelope is capped at 64 KiB per record (a record over it is stored without a raw copy and
  counted); a shred leaves a permanent marker per subject and app (P-179); an account erasure
  walks every tenant, one shred transaction per tenant; the operator entry is a CLI command, not
  an API operation; the `listIssueEvents` raw-copy assertion moves to O-3a.
- **G-2**: opt-in script, no HTML injection (P-180); browser field names are not recorded as
  seen fields (P-182); all anonymous batches of an app share one bucket, signed-in visitors get
  their own (T-181); privacy mode keeps `console_error` (P-181); the widget button stays off
  (`reports.widget_enabled`, off on staging); the API process writes browser records.
- **The two halves are not joined yet**: browser batches keep no raw copy until G-4 routes
  signed-in batches through `ingest_visit` (T-168). Before that, the erasure job must write the
  shred marker in every app of the tenant (T-183): O-3b's independent Kimi pass found that it
  marks only apps where the person already has keys. No production path writes a raw copy
  today, so the integration kept O-3b and made T-183 a condition of G-4.

Choices of run 26 (D-4, X-2, B-3a, V-1a; provisional, `docs/digests/2026-12-09-run26.md`):

- **Migration numbers follow `main`, dense** (0032 D-4, 0033 X-2, 0034 B-3a), not the planner's
  per-card numbers (0036 to 0040); W-5 and V-1a, not merged, take the next free numbers.
- **D-4**: restore points are full snapshots on the data cluster, 64 per database
  (`RUUM_DATABASE_RESTORE_POINT_CAP`), named points at most a quarter, 7-day retention for every
  reason; an in-place restore keeps the state right before the swap as its safety point; a
  restored sibling is not a branch (`template.node_id` is not its parent). The numbers wait for
  the person (backlog P-185).
- **X-2**: receipts live 90 days (P-186); the previous release cannot decode the actor kind
  `issue_receipt` and drops `issue_reveal` e-mails during the rollout, accepted for this release
  (backlog T-184: a compatibility release before the next new kind). No production path files a
  report yet (G-4), so the two findings of the integration's fresh Kimi pass (a reopen without
  a raw copy drops the e-mail deletion date; `Debug` of report rows prints e-mail and revealed
  values) are conditions of G-4 (T-200).
- **B-3a**: revocation is bounded by the 3-second answer cache (since card GW-FEED about a second); partner
  keys are refused on static sites, previews and any host other than the app's apps-domain host;
  rate limits per gateway process.
- **V-1a is not merged** (T-199: a revoked public-apps approval does not close a `signed_in`
  publication; a cleanup can raise an app from `platform` back to `public`). Its choices stand for
  when it lands: app items only, databases wait for card V-1b (T-195); public visitors get no app
  role until a small card decides it (T-194, P-188).
- **W-5 is not merged** (a DNS error keeps a moved domain active, T-196). Its choice stands for
  when it lands: certificates from the edge's on-demand TLS, not ACME in the gateway.

Milestones after run 25: M1 and M2 are done. M3's cards are all merged (L-2 and W-2d in run 25):
the template makes a database, an app with a ready preview and issue templates in one call; the
publish of an app with migrations waits for W-3a-m, and the M3 benchmark task over MCP is not
run yet (it also needs a person, P-173). M4 after run 25b: X-1, G-2 and O-3b (the second half
of O-3) are merged; O-3a, X-2, G-4 and U-4b are open, and the report widget stays off until G-4.
M4 after run 26: X-2 (receipts and reveal requests) is merged too, so X-1, X-2, G-2 and O-3b are
done; O-3a (errors into issues), G-4 (the report origin) and U-4b (the report and receipt pages)
are open. Not in a milestone: D-4 (step 2) and B-3a are merged; W-5 and V-1a are not.

Choices of run 27 (OPS-5, O-3a, W-3a-m, W-5, V-1a, M-2a, U-4a; provisional,
`docs/digests/2026-12-10-run27.md`):

- **Migration numbers follow `main`, dense**: 0035 and 0036 O-3a, 0037 W-3a-m, 0038 W-5, 0039 V-1a
  (each card had 0035 on its branch).
- **OPS-5**: the CI tenant isolation job is one job of four parts (`suites` and three shards of
  the Postgres permission matrix, `RUUM_SUITE_SHARD`); the test kit shares one database and app
  store per run (T-198).
- **O-3a**: no pseudonym in the platform database (the user sketch); counts are best effort; an
  admission timeout stores the new errors without an issue (T-202); the numbers wait for a staging measurement (O-70).
- **W-3a-m**: the publish rollback is D-4's in-place restore job; without a safety point the
  migrations are kept (P-193); a forced rollback is bound into the agent's approval.
- **W-5**: merged behind its switch; certificates from the edge's on-demand TLS; a `tls_ask` or an
  activation of a `pending_certificate` host needs a proof at most 15 minutes old with no newer
  unanswered attempt; an active domain without an answered re-check for 3 days goes back to
  `pending_dns` (taken without asking the person, P-191).
- **V-1a**: merged without the design 12.7 read-only release (P-190, as W3B-9); app items only;
  public visitors get no role until PUBROLE-1.
- **M-2a**: `.env` files never go into the archive; a person's publish needs `--yes` in scripts.
- **U-4a**: no "Issues" entry in a folder's row menu and no "Issue" in the Files "New" menu yet
  (P-156 pins those menus; T-216); new Estonian texts stay `machine` (P-192).

Milestones after run 27: M1 and M2 are done. **M3**: W-3a-m is merged, so the template's app
publishes with its migrations; the M3 benchmark task over MCP is not run yet (it needs M-2b and a
person, P-173). **M4**: X-1, X-2, G-2, O-3b, **O-3a** (errors into issues) and **U-4a** (the
issues UI) are merged; G-4 (the report origin, with T-168, T-183, T-200) and U-4b (the report and
receipt pages) are open, and the report widget stays off until G-4. Not in a milestone: W-5 and
V-1a are merged; M-2a (the CLI, M1's last card) is merged.

Choices of run 28 (OPS-6, PUBROLE-1, U-4c; provisional, `docs/digests/2026-12-12-run28.md`):

- **No migration in run 28**: `public_role` lives in the `apps.settings` jsonb; the highest
  migration stays 0039.
- **OPS-6**: `release.sh` reruns the sqlx `PoolTimedOut` at test pool setup (T-220) only when at
  most 3 tests of a job show it and only the fixtures' own messages count; the Sigstore
  transparency-log outage gets up to 3 reruns of the failed image jobs, 5 minutes apart, and the
  attestation stays required. The CI unit job's throwaway Postgres runs with `fsync`,
  `synchronous_commit` and `full_page_writes` off (a CI line of the card, decision 0008-3).
- **PUBROLE-1** (decision 0010): setting `public_role` is a `manage` (configure) action, also on
  an app that is already public; opening the app stays an owner or admin action with platform
  approval. `app.yaml`'s `public_role` without `access: public` is stored at a person's first
  publish and has no effect while access is `platform`; a stored role is never replaced by a
  later `app.yaml`. Signed-in outsiders admitted by a `signed_in` publication now get no app
  role (before: the `default` role; PR1-2 asks the person). A guest keeps the `default` role
  only with their own access (a direct grant, a group, a member link, or `view` through the
  folder tree), never through `user:*`. A publication that opens an app does not name its stored
  role yet (PR1-1).
- **U-4c**: web only. Hidden actions follow the contract's rights (domains and API keys need
  `manage`; domains also the space switch and a team admin; Logs and traffic `read_telemetry`;
  Backups create `query_write`, restore `change_schema`). The Backups tab says that
  point-in-time restore is not available (planner decision 4) and sends no request for SQLite.
  A failed template setup keeps what the earlier steps made (planner decision 8) and says so.
  "Give access" builds an `app.yaml` snippet to copy (no bindings API). Missing secrets in the
  publish dialog are a warning, not a block. "New project from template" is on the Apps toolbar
  only (P-197). The app approval view shows `changes.force` and `changes.force_across` (T-207).
  New Estonian texts stay `machine` (P-200).
- **Not accepted**: G-4 and W-3c stay on their branches (T-225, T-226); both stopped when the
  Mac's disk was full.

Milestones after run 28: M1 and M2 are done. **M3**: unchanged (the M3 benchmark over MCP needs
M-2b and a person, P-173). **M4**: unchanged at 6 of 8 parts (X-1, X-2, G-2, O-3b, O-3a, U-4a
merged); G-4 is built but not accepted (T-225), U-4b is open, and the report widget stays off.
Not in a milestone: OPS-6, PUBROLE-1 and U-4c are merged.

Choices of run 29 (OPS-7, G-4; provisional, `docs/digests/2026-12-13-run29.md`):

- **No migration in run 29**: the highest migration stays 0039 (W-3c's 0040 is not merged).
- **OPS-7**: every push of a branch named `integ*`, `rel*`, `ops*` or `s3*` builds all six
  images without pushing; other branches build only when they touch the image paths.
  `release.sh` waits for those builds before `main` moves, so a branch with another name that
  changes no image file cannot be released. The T-222 fix is in the tests (pools of their own for
  the `publication` Postgres tests); the `Arc` cycles of `Services::in_memory()` stay (T-229).
  `deploy/images/check-includes.py` errs towards failing (T-230).
- **G-4**: the limits, the full-map rule, the receipt rule, outsiders on public apps, screenshots
  and drawings refused, view by visit instead of a stored snapshot: see "Reports as built (G-4,
  run 29)" and backlog T-231 to T-236, T-238, T-239, P-201 to P-203. Design 9.7 now says "who
  cannot see the issue" for the receipt and "per workspace" for the limits.
- **Not accepted**: W-3c stays on `s3/w-3c-r2` (T-237): Kimi round 4 asked for changes.

Milestones after run 29: M1 and M2 are done. **M3**: unchanged (the M3 benchmark over MCP needs
M-2b and a person, P-173). **M4 reports**: **7 of 8 parts** (X-1, X-2, G-2, O-3b, O-3a, U-4a and
now **G-4** merged); U-4b (the report and receipt pages) is the last part, and the report widget
stays off until it is built and the report origin is routed (T-238). Not in a milestone: OPS-7 is
merged.

Choices of run 30 (U-4b; provisional, `docs/digests/2026-12-14-run30.md`):

- **No migration in run 30**: the highest migration stays 0039 (W-3c's 0040 is not merged).
- **U-4b**: only `?app_origin=` is read from the report link (the draft's `route`,
  `app_version` and `error_reference` parameters were removed after Kimi, T-244); Ruum app
  hosts start the handoff without a click, other hosts after one (T-243); records only after a
  shown preview; the receipt token leaves the address at once; "Ask to see more" on the issue
  page is kept (P-206); the new Estonian messages are `machine` (P-205). See "Report pages as
  built (U-4b, run 30)".
- **The report widget stays off**, on staging too (P-204): staging runs at least 2 gateway
  replicas and codes and sessions live in one gateway process (T-235), and no browser run with a
  real gateway exists yet (T-241). Decision 0006-19 (on for `platform` apps) applies once it goes
  on.
- **Not accepted**: W-3c stays on `s3/w-3c-r3` (T-246): the second review found one required
  change after Kimi round 9 APPROVE.

Milestones after run 30: M1 and M2 are done. **M3**: unchanged (the M3 benchmark over MCP needs
M-2b and a person, P-173). **M4 reports**: **done, 8 of 8 parts** (X-1, X-2, G-2, O-3b, O-3a,
U-4a, G-4 and now **U-4b** merged). Every part is built and tested on its own; the milestone's
test "file a report and fix the issue" has not yet run end to end with a real gateway (the
browser tests intercept the gateway paths; T-241), and the widget switch stays off (P-204).

Choices of run 31 (W-3c, V-1b; provisional, `docs/digests/2026-12-15-run31.md`):

- **Migration 0040** (`0040_auto_rollback.sql`, W-3c): two new tenant-scoped tables with forced
  row-level security (`app_gateway_metrics`, `app_rollback_watches`); expand only, the previous
  release does not read them. V-1b needs no migration.
- **W-3c**: the `5xx` rule counts visitors, not requests (W3C-D1); the accepted limits of W3C-D2
  (anonymous-only public apps roll back only on crashes and failed checks, five colluding admitted
  people can force a rollback, one crash or one failed check rolls back; card W-3d changed this in
  run 54: no crash and no failed check rolls back); an automatic release
  has 15 minutes up to its final write and none starts more than 30 minutes after a watch ends
  (P-210); a settings change of `auto_rollback` waits up to 30 s for the live switch, then `409`.
  The integration wrote the contract text (W3C-1). See "Automatic rollback as built (W-3c, run
  31)". Database-level timeouts were open (T-247; built by CORE-3, see "Limits of the core pool").
- **V-1b**: `queryPublicDatabase` is a separate additive operation, not an extension of
  `queryDatabase`; plain `SELECT` only (no `WITH`, `NATURAL JOIN`, `ROLLUP`/`CUBE`/`GROUPING
  SETS`, at most 8 tables, no name over 63 bytes on Postgres); a NULL in a hidden column stays
  NULL (P-207); no CORS (P-208); SQLite databases may be published, with the token heuristic as
  the only barrier there (T-249, P-209); limits per process (T-250); no `database_queries` row for
  public queries (design 21.2). Decision 0009 item 10 keeps the person's text with a note below
  it.
- **Not accepted**: none.

Milestones after run 31: M1 and M2 are done. **M3**: unchanged (the M3 benchmark over MCP needs
M-2b and a person, P-173). **M4 reports**: **8 of 8 parts built** (unchanged since run 30); the
end-to-end run with a real gateway is open (T-241) and the report widget stays off (P-204). Not
in a milestone: **W-3c** (the automatic rollback of "Deploy, publish, roll back", layer 1 of
design 19.1) and **V-1b** (public databases, the database part of V-1) are merged.

Choices of run 32 (PUBQ-2, B-3b with G-3; provisional, `docs/digests/2026-12-16-run32.md`):

- **Migrations 0041 and 0042**: `0041_public_query_limits.sql` (PUBQ-2: a new tenant-scoped
  table with forced row-level security) and `0042_app_api_bindings.sql` (B-3b: relaxes the scope
  check of `app_bindings` for preview API rows). Both expand only; the previous release neither
  reads the new table nor writes `api` rows. B-3b's draft took 0041 too; the integration renamed
  it.
- **PUBQ-2**: the visitor limit in Postgres counts per workspace (P-212); the timeouts cover the
  public path only, the rest of the core pool waits for measured values (T-259); the outside
  draft's pool-wide timeouts were removed. Closes T-249 and T-250; the SQLite public path now has
  the AST check (P-209 stays open for a function allow-list, T-258).
- **B-3b with G-3**: the core signs the `Ruum-User` of internal calls and is the second holder of
  the user-token key (note under decision 0006-1, P-213); `issueBindingToken` is a new additive
  runtime operation; previews call the live called app with its live `preview_scopes`; a
  delegation that carries an agent is refused; at most 3 hops; 1200 checks a minute per calling
  principal and core process (P-211, T-256); API binding and API names that end in `_` are
  refused (`422 name_not_dns`, now in the manifest contract text); staging wiring is open
  (T-253). The gate of `CallerNetwork` is in place since card RT-GATE (run 33, T-252): see
  "The caller network gate (RT-GATE, run 33)". See "API bindings as built (B-3b with G-3, run
  32)".
- **Not accepted**: none.

Milestones after run 32: M1 and M2 are done. **M3**: unchanged (the M3 benchmark over MCP needs
M-2b and a person, P-173). **M4 reports**: **8 of 8 parts built** (unchanged since run 30); the
end-to-end run with a real gateway is open (T-241) and the report widget stays off (P-204). Not
in a milestone: **B-3b with G-3** (apps calling apps, design 9.10) and **PUBQ-2** (the V-1b
follow-ups) are merged; the runtime API that B-3b needs is still deployed nowhere (T-252, T-253).

Choices of run 33 (TEST-6, RT-GATE, G-3c; provisional, `docs/digests/2026-12-17-run33.md`):

- **No migration in run 33**: the highest migration stays 0042.
- **TEST-6**: a mutation pattern must match its file exactly once (`/g` patterns at least once);
  the CI job `rust-lint` checks every pattern without a build. Shards take the longest name
  prefix (`apps`, `apps-binding`, `apps-roles`). The visual test waits until no API call has run
  for 400 ms. The integration fixed the 320 px reflow defect of the members page that this wait
  showed (the table wrap is the containing block of its absolutely placed parts).
- **RT-GATE**: closes T-252. The route `peer/tenant` takes no token; workload tokens are checked
  against the deployment, delegated tokens against the instance (claim `ins`); a refused peer is
  `401 unauthenticated`; Docker is not wired in `ruum-server` (I-4); the Kubernetes lookup is not
  cached and not measured (P-217, T-271). See "The caller network gate (RT-GATE, run 33)".
- **G-3c**: the limits of P-215; the order "no audit record, no call" and, in status mode, "no
  telemetry row, no answer" (P-216); status rows off by default until the next release (T-264);
  the cap and the deadline use the code `unavailable` with hints. See "Internal gateway
  follow-ups as built (G-3c, run 33)".
- **Not accepted**: none.

Milestones after run 33: M1 and M2 are done. **M3**: unchanged (the M3 benchmark over MCP needs
M-2b and a person, P-173). **M4 reports**: **8 of 8 parts built** (unchanged since run 30); the
end-to-end run with a real gateway is open (T-241) and the report widget stays off (P-204); run
33 adds nothing to M4. Not in a milestone: apps calling apps (design 9.10) now has its gate
(RT-GATE) and the safe subset of the internal gateway follow-ups (G-3c); the runtime API can be
deployed once T-253 (with T-272) is done.

Choices of run 34 (TEST-7, G-3d, RT-DEPLOY; provisional, `docs/digests/2026-12-18-run34.md`):

- **No migration in run 34**: the highest migration stays 0042.
- **TEST-7**: closes T-268, T-269 and T-270. The DNS rows of the sandbox network test take their
  control from a container on a network in the mutated state (fail closed). Two tenant filters
  that look up by a globally unique node ID get a "wrong tenant" mutation (`tenant_id <> $1`), not
  a "no filter" one, which no test could kill. New shards `databases-query` and `issues`.
- **G-3d**: closes T-264, T-266, T-274 and items 1 to 3 of T-267 and 3 and 4 of T-273. Status
  rows on by default; the largest call deadline is now 30 s (was 60 s) and the body read at most
  10 s; 60 s of clock skew between cores is assumed (not measured); the ticket claim is kept
  300 s. See "Internal gateway follow-ups as built (G-3d, run 34)".
- **RT-DEPLOY**: closes T-271 and T-272; T-253 stays open until the binding path has passed once
  on staging. The runtime API binary ships in the `ruum-gateway` image; staging has Flannel, not
  Cilium, so the boundary between apps is "never directly, only through the runtime API's
  binding check" (a per-binding network rule was rejected); the release passes with the binding
  path `BLOCKED` until the person deploys the two test apps; no cache for the Kubernetes peer
  lookup yet. See "The runtime API on staging (RT-DEPLOY, run 34)".
- **Not accepted**: none.

Milestones after run 34: M1 and M2 are done. **M3**: unchanged (the M3 benchmark over MCP needs
M-2b and a person, P-173). **M4 reports**: **8 of 8 parts built** (unchanged since run 30); the
end-to-end run with a real gateway is open (T-241) and the report widget stays off (P-204); run
34 adds nothing to M4. Not in a milestone: apps calling apps (design 9.10) is complete in code
for HTTP within one tenant and is deployed to staging by the first release after run 34; the end
to end proof waits for the person's test apps (T-253).

Choices of run 35 (TEST-8, APPS-STG; provisional, `docs/digests/2026-12-19-run35.md`):

- **No migration in run 35**: the highest migration stays 0042.
- **TEST-8**: closes T-281 and T-284, the short-claim items of T-282 and the DNS part of T-283.
  The Docker memory case reruns a lost OOM report (at most 3 runs) instead of a driver change;
  `release.sh` reruns a DNS row once when the runner's Docker DNS could not forward; the marker
  `# runtime-network: check` lets a test or ops script name the caller network setting in a check
  (an allowlist, only in `tests/` and `ops/` shell scripts).
- **APPS-STG**: the registry keeps every manifest until T-287 (sweep, quota, erasure: the next
  card); the content store keeps every app release for ever (accepted growth risk); held versions
  take no bucket and no count slot (DESIGN "version policy"); the node22 checks are on by default;
  the person, not an agent, deploys a lost app again. See "node22 apps on staging again (APPS-STG,
  run 35)".
- **Not accepted**: none.

Milestones after run 35: M1 and M2 are done. **M3**: unchanged (the M3 benchmark over MCP needs
M-2b and a person, P-173). **M4 reports**: **8 of 8 parts built** (unchanged since run 30); the
end-to-end run with a real gateway is open (T-241) and the report widget stays off (P-204); run
35 adds nothing to M4. M2 on staging works again once the person deploys the smoke app after the
release (node22 apps had no image from 2026-12-02). Apps calling apps: unchanged; the release's
sandbox checks run for real from this release (T-280).

Choices of run 36 (OPS-8, RT-TOKEN, REG-CAP; provisional, `docs/digests/2026-12-20-run36.md`):

- **Migration 0043** (REG-CAP, `0043_app_deployment_image_swept.sql`): two nullable columns on
  `app_deployments` (`image_unkept_at`, `image_swept_at`), expand only; the previous release
  neither reads nor writes them. The files are `0001` to `0043`, dense.
- **OPS-8**: a cluster read that keeps failing is an `ERROR` line and the check ends
  `INCOMPLETE` with exit 2 (it still stops the release); a check FAIL is never repeated by
  `release.sh`, also next to a network error; fixed-name probe pods are deleted before they are
  made; the token copy of `runtime-api-check.sh` is never repeated.
- **RT-TOKEN**: closes T-277 in code (the live proof is the first release's
  `ops/runtime-api-check.sh`). Renewal at 5 minutes of a 15-minute token; a run start keeps a
  token made less than 2 minutes before; a per-run token key that only the supervisor holds; a
  launch of a deployment that no longer serves is refused; runs launched before the release keep
  their token without renewal until they end (T-297; the cause was the check of the pod against
  the current settings, fixed by card SANDBOX-2). See "The sandbox supervisor".
- **REG-CAP**: closes T-287 and I613-4. The limits are provisional constants (P-222): tenant
  quota 2 GiB, registry budget 14 GiB, grace 1 hour, build drain 2 hours, sweep every 15
  minutes, `GHOST_BRAKE` 3. Every published version keeps its image (T-304); a missing tenant's
  images go only with `ruum-server registry-sweep <tenant>`; node22 stays off without the sweep
  user; erased bytes are gone within about 30 hours (T-299). See "App images: sweep, quota,
  erasure (REG-CAP, run 36)".
- **Not accepted**: none.

Milestones after run 36: M1 and M2 are done. **M3**: unchanged (the M3 benchmark over MCP needs
M-2b and a person, P-173). **M4 reports**: **8 of 8 parts built** (unchanged since run 30); the
end-to-end run with a real gateway is open (T-241) and the report widget stays off (P-204); run
36 adds nothing to M4. M2 on staging: node22 images are now bounded and erased (REG-CAP), and a
sandbox older than 15 minutes keeps a valid workload token (RT-TOKEN). Apps calling apps: the
token half of the sandbox checks is fixed in code; the first passing release closes T-280.

Choices of run 36b (PREV-START, SWEEP-FIX; provisional, `docs/digests/2026-12-21-run36b.md`):

- **No migration** (the files stay `0001` to `0043`), no contract change, no new setting or
  secret.
- **PREV-START**: run tokens use `may_run` (a deployment that serves, or a `running` preview
  that has not expired) and, for a live identity with no row, `release_start` (a UUIDv7 ID of
  the last 10 minutes, 60 s skew, not the app's live deployment). The runtime API's `serving`
  stays ready only (P-226, T-307, T-308). See "The sandbox supervisor".
- **SWEEP-FIX**: only an all-`NAME_UNKNOWN` `400` (or a `404`) of a repository means "not
  there", never of the catalog; a failed delete is logged, counted and retried next run; the
  brake is 3 failures in a row or 120 s per app (P-225); each run draws a new random delete
  order with no state (T-311; the integration's Kimi rounds 4 to 8 rejected orders kept in
  memory). See "Failed deletes (SWEEP-FIX, run 36b)".
- **Not accepted**: none.

Milestones after run 36b: M1 and M2 are done; on staging, new node22 previews and publishes start
again after this release (run 36 broke them) and the image sweep reclaims again. **M3**:
unchanged (the M3 benchmark over MCP needs M-2b and a person, P-173). **M4 reports**: **8 of 8
parts built** (unchanged since run 30); the end-to-end run with a real gateway is open (T-241)
and the report widget stays off (P-204); run 36b adds nothing to M4.

Choices of run 37 (INT-COLD, PLAN-ADMIN; provisional, `docs/digests/2026-12-22-run37.md`):

- **No migration** (the files stay `0001` to `0043`), no new setting or secret. One additive
  contract change: `setTenantPlan` and its schemas in `contracts/admin/openapi.yaml`, and `413`
  on both console writes. `contracts/openapi.yaml` is unchanged.
- **INT-COLD**: the internal gateway holds a call while the called app wakes, inside the call
  deadline of 30 s; held calls 16 per tenant and 128 in all (P-229); a called app that refuses
  connections now gives `504` after the deadline instead of `502` at once. See "Apps calling
  apps".
- **PLAN-ADMIN**: a downgrade over a count is refused with no override; other lower limits need
  a confirmation bound to the exact list (not to the tenant); a move from Free lists the version
  count (P-230). See "Plan changes by a platform admin" in "Costs and metering". C-4 gains the
  plan control; its own admin origin and Zitadel organisation are still open.
- **Not accepted**: none.

Milestones after run 37: M1 and M2 are done; apps calling apps: a bound call to a sleeping app
is held while it wakes (live proof after the test caller is deployed again, T-313). **M3**:
unchanged (the M3 benchmark over MCP needs M-2b and a person, P-173). **M4 reports**: **8 of 8
parts built** (unchanged since run 30); the end-to-end run with a real gateway is open (T-241)
and the report widget stays off (P-204); run 37 adds nothing to M4.

Choices of run 38 (PLAN-2, REPORT-4, GW-SHARED; provisional, `docs/digests/2026-12-23-run38.md`):

- **Migrations 0044** (PLAN-2, `0044_tenant_version_grace.sql`: three nullable columns on
  `tenants`) and **0045** (GW-SHARED, `0045_gateway_report_state.sql`: two tables and nine
  functions; numbered 0044 on its branch, renumbered at the integration). Both expand only.
  Contract changes are additive: `409` on `registerAgent`, `enableAgent`, `oauthConsent` and
  `putContent`; `details.versions_kept_days` in the admin contract; later `links` keys in
  `issue.schema.json`; one sentence on `handOffAppReport`.
- **PLAN-2**: the tenant row is the limit lock; a grace of 30 days for version history after a
  downgrade (P-231). See "Plan limits under races" in "Costs and metering".
- **REPORT-4**: atomic filing by a preallocated ID and a compensating path (P-233). See "Atomic
  report filing" in "Issues and reports".
- **GW-SHARED**: the shared report store is the platform's Postgres through narrow functions of
  the gateway's role, not a core route and no new service (P-232). The integration raised the
  role's `connectionLimit` from 32 to 40 (12 connections per pod, T-327).
- **Not accepted**: none. PLAN-2's and GW-SHARED's last Kimi re-checks owe a verdict (Kimi
  monthly limit, T-324): they run on the integrated `main` before the release.

Milestones after run 38: M1 and M2 are done. **M3**: unchanged (the M3 benchmark over MCP needs
M-2b and a person, P-173). **M4 reports**: **8 of 8 parts built** (since run 30); run 38 closes
four of the widget's preconditions: atomic filing (T-231), the release before keeps later links
(T-239), the real-gateway browser run (T-241) and the live header check (T-242), and most of
T-235 (codes, sessions and windows shared by the replicas). Left before the widget switch
(P-204): the visit map per replica (T-325), the replica check on staging (T-326), measured
limits (T-232 to T-234), and the open questions P-202 and P-203. Plan limits (C-4) now hold
under races, except typed copies (T-319).

Choices of run 39 (LIMITS-3, REPORT-5, REPORT-LIM; provisional, `docs/digests/2026-12-24-run39.md`):

- **Migration 0046** (REPORT-5, `0046_gateway_visit_map.sql`: one table and three functions of
  the gateway's role), expand only. Contract changes are additive text only (`copyNode`, the
  providers README). One new staging secret (`STG_GATEWAY_TELEMETRY_TOKEN`); the chart sets
  `RUUM_PLAN_DOWNGRADES=on`.
- **LIMITS-3**: typed copies count against the plan under the limit lock (T-319); a held call
  counts once, with at most 40 uncounted questions per counted check and core replica (T-312);
  the chart sets `on` (T-331; P-235). See "Plan limits under races" and "Apps calling apps".
- **REPORT-5**: the visit map shared by the gateway replicas, written only for apps with reports
  on (T-325; P-236); the replica check in the release (T-326); the connection budget (T-327).
  See "The visit map across gateway replicas".
- **REPORT-LIM**: the measured report limits and the address buckets (T-232 to T-234; P-237).
- **The integration**: the visit store got a pool of its own (one connection), so the report
  state keeps its four (Kimi's final re-check of run 39); a gateway pod opens at most 13.
- **Not accepted**: none.

Milestones after run 39: M1 and M2 are done. **M3**: unchanged (the M3 benchmark over MCP needs
M-2b and a person, P-173). **M4 reports**: **8 of 8 parts built** (since run 30), and run 39
closes the widget's preconditions T-325, T-232 to T-234 and O-65; T-326 is wired and closes with
the first passing release run. Left before the widget switch (P-204, the person's decision): the
release's replica check, the measurement of the core's filing (T-343), the error-group link (the
rest of T-235), and the questions P-202, P-203 and P-237. Plan limits (C-4) now hold for typed
copies too.

Choices of run 40 (RT-SEC, REPORT-6, APP-HEAL; provisional, `docs/digests/2026-12-25-run40.md`):

- **Migrations 0047** (RT-SEC, `0047_app_release_starts.sql`) and **0048 to 0050** (APP-HEAL,
  `0048_app_image_heals.sql` and two indexes built `CONCURRENTLY`; the card had them as 0047 to
  0049), expand only. Contract changes are additive: the reason `image_rebuilding` of
  `publishAppDeployment` and `restoreVersion`, and the header `Ruum-Report-Address` of the
  gateway's report answers.
- **RT-SEC**: `peer/tenant` on a listener of its own, 8496 (T-275); run tokens of a start before a
  release rest on a stored record (T-307), those of a preview on its running start stage, at most
  10 minutes (T-308); a new key is accepted by the runtime API and the core before it signs
  (T-276; P-238). See "The sandbox supervisor" and "The runtime API on staging".
- **REPORT-6**: the release proves the client address of a report request through the edge
  (T-348) and needs `STG_SMOKE_REPORT_HOST`; the core's filing is measured (T-343): at least 15
  reports a second against a limit of 500 an hour per tenant, so no limit changes (P-237, P-239).
- **APP-HEAL**: a lost image of a release is rebuilt from its stored source (T-288), and content
  maintenance holds the source versions of kept deployments (T-286; P-240). See "Lost app images
  come back".
- **The integration**: the staging check that deletes a live image holds the live switch, so no
  release goes live meanwhile (Kimi's final re-check of run 40).
- **Not accepted**: none.

Milestones after run 40: M1 and M2 are done. **M3**: unchanged (the M3 benchmark over MCP needs
M-2b and a person, P-173). **M4 reports**: **8 of 8 parts built**. T-326 passed at run 39's
release and T-343 is measured. Left before the widget switch (P-204, the person's decision): the
first passing edge check at run 40's release (T-348), the error-group link (the rest of T-235),
and the questions P-202, P-203 and P-237. M2 on staging: a lost app image comes back without its
owner.

Choices of run 41 (I-8, R-5; provisional, `docs/digests/2026-12-26-run41.md`):

- **Decisions 0011 and 0012** (the person, 2026-12-22): keeping times, the live and the last 10
  app versions, no rollback from one visitor's crash, events in Postgres without NATS; sign-in for
  outside services. Decided, not built.
- **Migrations 0051** (I-8, `0051_app_usage.sql`, seven tables), **0052** (R-5, `0052_app_jobs.sql`)
  and **0053** (an index built `CONCURRENTLY`), expand only (the cards had them as 0047 and 0048).
  No contract change, no new `et` message.
- **I-8**: the use of apps is stored per hour and `Usage.apps` is filled; the hard caps are built
  and off for every plan (P-249). The request counts of the gateways need the gateway's
  credential now. See "Costs and metering".
- **R-5**: the job scheduler, on staging with card JOBS-1 (O-83; P-250). See "Scheduled
  jobs as built".
- **The integration** (Kimi's re-check of the integrated tip): no step of a job wakes or keeps a
  sandbox of a space over its usage cap, and the rebuild of a lost image is charged to the app.
- **Not in this run**: CORE-3 (its last change is in run 42). **Not accepted**: none.

Milestones after run 41: M1 and M2 are done. **M3**: unchanged (the M3 benchmark over MCP needs
M-2b and a person, P-173). **M4 "reports and more"**: the report parts stay 8 of 8 built; of the
other cards, R-5 is built now (off), R-6 and R-4 are not. The edge check (T-348) passed at run 40's
release. The widget still waits for the rest of T-235, P-202 to P-204 and P-237, and since T-5 also
for the fixes of T-451 and T-452 (built in run 42). I-8 completes the metering of the step without
prices and caps.

Choices of run 42 (CORE-3, SQL-SAFE, SBX-2, GW-2, PRIV-1, PRIV-2, SANDBOX-2; provisional,
`docs/digests/2026-12-27-run42.md`):

- **Migrations 0054** (CORE-3, drops the trigger of the plan gate), **0055 to 0069** (CORE-3, 15 indexes,
  each built `CONCURRENTLY` in a file of its own), **0070** (SQL-SAFE) and **0071** (SANDBOX-2). The
  release before (run 41) works with all of them. The contract changes are additive, but one: `email` can
  be absent in the answer for a pending invitation (P-254).
- **CORE-3**: limits of the core pool, a list of functions and no index order for public queries. See
  "Limits of the core pool" and "Public projects" (P-251).
- **SQL-SAFE**: bounds of a statement and of its answer, the classes of children and partitions,
  `EXPLAIN` for people with `manage`. See STEP2 "The engine security model", 9 (P-252).
- **SBX-2** and **SANDBOX-2**: see "The sandbox supervisor" and "Restart after an end" (P-253). An
  address of a sandbox is at most 1 s old when a connection to it begins, and a build waits until the
  network policies hold for its pod.
- **GW-2**: see "Platform secrets and open requests at the gateway" (P-253).
- **PRIV-1** and **PRIV-2**: who sees what of a published app, and what a report holds (P-254, P-255).
- **Decision 0011, points 5 to 7** (the person, 2026-12-22): the visitor cookie, shared values, consent.
  Decided, not built (T-498).
- **The integration** (Kimi's re-check of the integrated tip): a wake moves `PATH` and `LD_*` of a record
  of the release before into the launch data before it makes the new pod. SANDBOX-2 makes the pod
  earlier than SBX-2 expected.
- **Not accepted**: none.

Milestones after run 42: M1 and M2 are done. **M3**: unchanged (P-173). **M4 "reports and more"**: the
report parts stay 8 of 8 built, and T-451 and T-452 are fixed. The widget still waits for the rest of
T-235, for T-492, P-202 to P-204 and P-237. R-6 and R-4 are not built, R-5 is off (O-83). The fixes of
T-5's two reviews are on `main`; T-444, T-453 and T-484 are left.

Choices of run 44 (OPS-9, OPS-10, GATEWAY-3, EGRESS-1; provisional, `docs/digests/2026-12-28-run44.md`):

- **Migration 0072** (OPS-9, one new table). The release before (run 42) works with it. The permission schema has
  the number 2: PRIV-1 of run 42 changed it after the card was built. The protection against an older server
  begins with the release after this one.
- **OPS-9** and **OPS-10**: `deploy/staging/README.md` ("Changing a secret", "The Postgres CA", "Zitadel's
  administrator", "Restore test", "NATS is gone") and `scripts/buildbox/README.md` (P-256, P-257).
- **GATEWAY-3**: see "App code on the gateway's origin" (P-258). `loginStart` for an app answers `200` with a page
  that posts the code, and not `302`: the one contract change that is not an addition.
- **EGRESS-1**: see "How an app runs" rule 2 and `crates/ruum-egress/README.md` (P-259). `egress.allow` works on
  Kubernetes. On staging the internet of apps is on (`egress.control` of the chart); `ops/egress-off.sh` turns it
  off at once.
- **The integration** (P-260): the server counts the bytes of each egress proxy apart, over the TLS control
  port; the check of the internet says SKIP while no test app is set, because that app can be built only when
  the internet is on; a server image says by a label that it knows the control port, so a rollback to run 42
  does not give the old server settings that it refuses; sandboxes say their disk use (O-86); a claim of a
  launch counts as in work for 28 s (Kimi's re-check).
- **Not accepted**: none.

Milestones after run 44: M1 and M2 are done; with EGRESS-1, a node22 app with npm dependencies can be built
on staging. **M3**: unchanged (P-173). **M4 "reports and more"**: the report parts stay 8 of 8 built, and no
finding of the gateway keeps the widget off any more. It still waits for the rest of T-235, for T-492 and for
the person (P-202 to P-204, P-237). R-6 and R-4 are not built, R-5 is off (O-83).

Choices of run 45 (JOBS-1, APP-KEYS, CONSENT-1 and, from run 43, TREE-1; provisional, `docs/digests/2026-12-29-run45.md`):

- **Migration 0073** (CONSENT-1, one new table and one new function; 0051 on its branch). It also replaces the sweep
  function of 0046 with the same signature, so the release before (run 44) works with it.
- **JOBS-1**: see "Scheduled jobs as built" and `deploy/staging/README.md` "Scheduled jobs on staging" (P-261).
  `jobs.enabled` is true from the first release with this card.
- **APP-KEYS**: see "The keys that check a visitor" and `contracts/apps/runtime.openapi.yaml` (P-262). The SDK refuses a token with
  an unknown `actor`, unless the app sets `allowUnknownActors`. This is a change of behaviour of the SDK and of the
  contract's text, not an addition; no such token exists today.
- **CONSENT-1**: see "No cookie without a use" (P-263). A visitor without sign-in has a new `sub` for each request.
- **TREE-1**: see `docs/FOUNDATION.md` "Permission changes: the outbox and the tree" (P-265). **Migrations 0074** (one nullable
  column of `authz_outbox`) and **0075** (one index, built `CONCURRENTLY`); 0072 and 0073 on its branch. The release before
  works with both. A change of the tree can answer `409` with `Retry-After` when others wait before it.
- **The integration** (P-264): the time that a report holds and shows its encrypted copies ends with the plan's
  logs also when the reporter removed a field (PRIV-2 next to CONSENT-1); the receipt page says that shared values
  go 30 days after the report closes.
- **The integration, after Kimi's re-check** (P-264): a refusal with a time to wait is never read as "done already" by a clean-up;
  a stored permission row names each relationship once, so the release before can send it; `tree-repair` starts no workers.
- **Not taken**: the other cards of run 43 (PUBLISH-2, FILES-SAFE, IDEMP-1, MAIL-1; see the digest).

Milestones after run 45: M1 and M2 are done. **M3**: an app in a sandbox can check its visitor, which the template with
sign-in needed (P-97); the benchmark is open (M-2b, P-173). **M4 "reports and more"**: reports 8 of 8 built and without a
cookie; the widget waits for the rest of T-235, for T-492 and for the person (P-202 to P-204, P-237). Scheduled
jobs (R-5) go on with the next release. R-6 and R-4 are not built.

Choices of run 46 (APP-ENV, SBX-3, IDEMP-1, FILES-SAFE, ERASE-1, DB-RENEW with LR-2, DATA-STG; provisional, `docs/digests/2026-12-30-run46.md`):

- **Migrations 0076 to 0083** (the numbers on the branches were 0072 to 0077). **0076** (a trigger on `idempotency_keys`) and **0077** (one new table
  and two triggers): IDEMP-1. **0078** (drops the foreign key from an agent's scope to `nodes`; short tries, about 7 minutes at most): FILES-SAFE. **0079** (what the
  feed keeps of a shorter journal), **0080**, **0081** and **0083** (one index each, built `CONCURRENTLY`) and **0082** (drops the foreign key from a hook
  delivery to its journal entry; gives up after 5 s for each table): ERASE-1. The release before (run 45) works with all of them.
- **APP-ENV**: every sandbox gets `RUUM_ISSUER`, `RUUM_AUDIENCE` and `RUUM_ENV` at its next start (`contracts/apps/runtime.openapi.yaml`).
- **SBX-3**: see "How an app runs" (P-266). In the network probe an open path of a pod **without** the wait, in its first moment, is a warning; the strict
  proof is the row of the supervisor's own wait.
- **IDEMP-1**: see "Idempotency keys and refresh tokens" (P-267).
- **FILES-SAFE**: limits of diffs, and the final deletion of expired trash, which stays off (`RUUM_TRASH_PURGE`; P-268, T-530).
- **ERASE-1**: decision 0011-1 as a dry run that counts (P-269, O-99); `deploy/staging/README.md` "Old records".
- **DB-RENEW and LR-2**: see "The database password of an instance" and "Open connections keep an app awake" (DBR-1, LR2-1).
- **DATA-STG**: the data cluster is off on staging (`DATA_CLUSTER=off`), in this release and the next one (DS-1 to DS-11).
- **The integration** (P-270): the comment of an app role has one form for DB-RENEW and DATA-STG (`ruum: app of <tag>`, then ` second`, ` for <holder> <issued>` and
  `, dropped with <database>` when they apply), and the pooler's login reads it; a busy tree is no "done already" for the clean-up of expired trash.
- **Not taken**: PUBLISH-2 and MAIL-1 (run 43; see the digest).

Milestones after run 46: unchanged from run 45. M1 and M2 are done. **M3**: an app with sign-in needs no setting of its own any more; the benchmark is open
(M-2b, P-173). **M4**: reports 8 of 8 built, the widget off (P-204); R-6 and R-4 are not built.

Choices of run 47 (PUBLISH-2, MAIL-1, GATEWAY-LOAD, WEBTEXT; provisional, `docs/digests/2026-12-31-run47.md`):

- **Migrations 0084** (PUBLISH-2: one table and nullable columns), **0085** (MAIL-1: a wider check of the kinds of mail), **0086** (MAIL-1: nullable columns of the
  restore points) and **0087** (GATEWAY-LOAD: new versions of two report functions and one new function) and **0088**
  (PUBLISH-2: an index, built `CONCURRENTLY`). The release before (run 46) works with all of them.
- **PUBLISH-2**: a publish and a preview outlive their request and their server, and the approver sees more of what an agent changed (P-271).
- **MAIL-1**: see `docs/decisions/0004-step2-spec.md`, point 5 (a restore keeps the stricter class), and P-272.
- **GATEWAY-LOAD**: see "Lookups of values that Ruum does not know" (P-273).
- **WEBTEXT**: the web app reads the codes and details of an answer, never its English sentence; `npm run test:reworded` holds it to that. Five screen choices wait for the person
  (P-136, P-166, P-174, P-197, P-216).
- **The integration** (P-274): a server that stops ends the keyed writes without a client first and then its publishes and previews; a migration that confirms classes does not
  sync the columns again, because it holds the lock that the sync would wait for; the key of a publish waits for its answer up to 2 hours after the client left, 10 minutes for every
  other write; an app gets a request twice at most, also when the second try goes to another address.

Milestones after run 47: unchanged from run 46. M1 and M2 are done. **M3**: the benchmark is open (M-2b, P-173). **M4**: reports 8 of 8 built, the widget off (P-204); R-6 and R-4 are
not built.

Choices of run 48 (APPROVER, SIGN-IN, PEOPLE, IMAGE-LIFE, A2W, REVIEW-46; provisional, `docs/digests/2027-01-01-run48.md`):

- **Migrations 0089 and 0090** (PEOPLE: an index, built `CONCURRENTLY`; the times of recent removals) and **0091 and 0092** (IMAGE-LIFE: nullable columns, two tables, two triggers; the order of older
  releases) and **0093** (A2W: a column with a constant default). The release before (run 47) works with all of them.
- **APPROVER**: an approval names and binds the interfaces and the secrets that a publish changes (P-276). `BOUND_VERSION` is 3, so approvals from before the release are stale.
- **SIGN-IN**: a sign-in has 20 minutes, at the platform and at the gateway, and one that fails ends on a page (P-277). The request of an agent to connect lives as long (SMALL-48, T-556).
- **PEOPLE**: a removal also ends the grants and the invitations that wait for the person's verified address (P-278).
- **IMAGE-LIFE**: see "Old versions make room" (P-280). Its three switches are off.
- **A2W**: see `docs/STEP2.md` (P-281). An agent's destructive statement or schema change answers `202` and waits for a person.
- **REVIEW-46**: a refusal that the client repairs (a missing or damaged chunk, a file that changed during a copy) gives its idempotency key up; every other answer keeps it.
- **The integration**: a yes to an agent's request stores the hash of what was approved and the end of the request in one statement, after it has checked that the version was not given up.

Milestones after run 48: unchanged from run 47. M1 and M2 are done. **M3**: the benchmark is open (M-2b, P-173). **M4**: reports 8 of 8 built, the widget off (P-204); R-6 and R-4 are
not built.

Choices of run 49 (TELE-KEEP, T-508, DBCOPY, DB-CLASSES, INV-ROLE; provisional, `docs/digests/2027-01-02-run49.md`):

- **Migrations 0094** (DBCOPY: the table of the jobs of databases and a trigger) and **0095 and 0096** (INV-ROLE: a nullable column, and its values from the audit). The release before (run 48) works with all of
  them. The statement of 0096 runs once more by hand after the rollout.
- **TELE-KEEP**: no answer shows telemetry past the days of the plan; old metrics and traces are hidden and counted, not deleted (T-512). The limits are P-279.
- **T-508**: an app whose role in a database ends loses its sessions, also one that is signing in.
- **DBCOPY**: making, branching and copying a database is a job with a lease; three tries, then `failed` (P-282). `RUUM_DATABASE_ORPHANS` is unset: unknown engine databases are counted, not dropped.
- **DB-CLASSES**: see `docs/STEP2.md` (P-283). A migration ends with the rights of `PUBLIC` taken back; a decided secret is stored with the row of its column.
- **INV-ROLE**: a lower role ends the open invitations to the person's address that would give more (P-284).

Milestones after run 49: unchanged from run 48. M1 and M2 are done. **M3**: the benchmark is open (M-2b, P-173). **M4**: reports 8 of 8 built, the widget off (P-204); R-6 and R-4 are
not built.

Choices of run 50 (SMALL-48, WEB-48, A2W-2, GW-FEED; provisional, `docs/digests/2027-01-03-run50.md`):

- **Migrations 0097** (A2W-2: a column with a constant default) and **0098** (GW-FEED: two tables and two functions). The release before (run 49) works with both.
- **SMALL-48**: the browser keeps the address of a sign-in for 4 hours, the sign-in itself 20 minutes (P-285). The version of a template of the own space also holds the hash of its content.
- **WEB-48**: a manager confirms or changes the class of a log field in the settings of the app (P-286).
- **A2W-2**: a renamed secret column stays secret until a person confirms its class (P-287). **The data cluster does not go on next to a server older than run 50**, also not after a rollback, and not before T-595 and T-604.
- **GW-FEED**: a gateway hears of a change within a second; without the feed the 3 seconds of the caches hold (P-288).
- **The integration**: a sign-out names its sign-ins to apps in one statement, at most 10,000.

Milestones after run 50: unchanged from run 49. M1 and M2 are done. **M3**: the benchmark is open (M-2b, P-173). **M4**: reports 8 of 8 built, the widget off (P-204); R-6 and R-4 are
not built.

Choices of run 51 (INFRA-48, WEB-49, EVT-A, DB-GATE; provisional, `docs/digests/2027-01-04-run51.md`):

- **No migration.** The files are `0001` to `0098`. The table of roles inside the data cluster gets a column by itself when it is first needed (DB-GATE).
- **WEB-49**: a lower role asks first only when an open invitation ends with it (P-289).
- **EVT-A**: the contract of events between apps is there and everything is off (P-290, P-291). `BOUND_VERSION` is 4. **The switch for topics goes on in a later release than this one.**
- **DB-GATE**: a database role gets a new name when it goes to the next version of an app; a copy without rows, or with masked ones, keeps no old default of a hidden column. **The data cluster does not go on next to a server older
  than this release**, also not after a rollback. The open conditions are in `docs/backlog/2027-01-04-run51.md` (P-293).

Milestones after run 51: M1 and M2 are done. **M3**: the benchmark is open (M-2b, P-173). **M4**: reports 8 of 8 built, the widget off (P-204); of R-6 only the contract is built (R-6a1, R-6a2); R-4 is not built.

Choices of run 52 (SMALL-49, OPS-13, LR-3; provisional, `docs/digests/2027-01-05-run52.md`):

- **Migrations 0099 and 0100**: a time in `principal_names` until which an invitation no longer lets a removed person in, filled once from the audit. Within a day after a removal of before this release, a new invitation does not count as new for that person (P-296).
- **OPS-13**: `release.sh` runs the network check before the checks that wake test apps. A check that could not run has its own exit code (3) and stops the release; it is never told as a wrong answer.
- **LR-3**: "Open connections and a removed right" above has the limits. A call of an app for a person goes on after the person signs out (P-294); while the core is silent, open connections go on for 7 to 10 s (P-295).

Milestones after run 52: unchanged from run 51.

Choices of run 53 (SMALL-50, EVTB1, DB-GATE-2; provisional, `docs/digests/2027-01-06-run53.md`):

- **Migrations 0101 and 0102**: 0101 dates the role changes that servers from before migration 0095 wrote; within a day after such a change an older invitation does not raise the member's role (P-299). 0102 makes the seven tables of events between apps.
- **EVTB1**: the store of events is there and nothing publishes or delivers (P-297). The server runs only its clean-up, the erasure of people and the purge of an app.
- **DB-GATE-2**: while a database has a secret column, an agent's change that can start code of the database is refused (decision 0004-41, P-298). `BOUND_VERSION` and `REVIEW_RULES` of a publish are 5, and the approval of an agent's statement or migration names its rules too (`review_rules` 1).
  The order for the switch is in "Switching the data cluster on". **Two releases with this card and `DATA_CLUSTER=off` come first.**

Milestones after run 53: as after run 51; of R-6 the contract and the store are built (R-6a1, R-6a2, R-6b1).

Choices of run 54 (ID-RULE, W-3d, LR-4, HUNT-FIX, API-RULES, SHARE-ADDR, SHARE-RULES; provisional, `docs/digests/2027-01-07-run54.md`):

- **Migration 0103** (LR-4): an index on the slots that name an instance, made while the table is in use. The release before (run 53) ignores it.
- **W-3d**: "Automatic rollback as built" above has the rule. After this release each app needs one clean watch before it can go back by itself (P-300). While servers of run 53 still run, they decide by the old rule.
- **LR-4**: "The old instance at a release" above has the times (P-301).
- **HUNT-FIX**: every token that Ruum signed is refused outside its one place in a header; a static file above 64 KiB is checked again while it downloads; the counts of the gateway have a share for each space (P-302).
- **API-RULES**: one table for counts per time window, where an IPv6 /64 is one client; four password checks of share links at once; an upload by WebDAV above 1536 MiB is refused (P-303).
- **SHARE-ADDR**: the server resolves a typed address, and mail goes to the address that the person holds now (P-304).
- **SHARE-RULES**: a sharing write compares the rights again under its lock; a folder with links to items that the caller may not share does not go to another folder; the cursors of lists are sealed (P-305).

Milestones after run 54: as after run 53; of the rollback rule W-3d and W-3p are built, and of the long-running apps LR-1 to LR-4.

Choices of run 55 (ADDSIGNIN, HEAVYMOVE, CHANGESUM, TRASHSTOP, WEBSAFE; provisional, `docs/digests/2027-01-08-run55.md`):

- **Migration 0104** (ADDSIGNIN): two tables and one more kind of mail. The release before (run 54) ignores them. The rules of a removed sign-in method hold when the last server of run 54 is gone.
- **ADDSIGNIN**: DESIGN 4.2.1 has the rules (P-306).
- **HEAVYMOVE**: DESIGN 2.3, "Large steps take a turn", has the numbers (P-307).
- **CHANGESUM**: "The summary before a person's own publish" above has the rule (P-308).
- **TRASHSTOP**: "Whether an app may run" above has the one rule, and what the trash and a purge do (P-309).
- **WEBSAFE**: a new memory of the web page that holds something of a person or of a space is cleared in `web/src/app/clearSession.ts`.

Milestones after run 55: as after run 54.

Choices of run 56 (FILESAFE2, APPREAD, CLISAFE, NAMESHOW, PROVSAFE, WEBSMALL, DBSAFE, SDKSAFE, ERASE-2a; provisional, `docs/digests/2027-01-09-run56.md`):

- **Migration 0105** (DBSAFE): `databases.lens_pending`, a column with a constant default. The release before ignores it.
- **FILESAFE2**: a new name refuses the characters that change the direction of the text (P-310). A name that is stored already stays valid.
- **APPREAD**: a source folder has bounds for its folders, its other items and the time of its reading (P-311).
- **CLISAFE**: without a home folder the command line asks where the credentials are.
- **NAMESHOW, WEBSMALL**: names and texts of others are shown through `shownName`; `web/scripts/check-shown-names.mjs` runs with the lint.
- **PROVSAFE**: "The state of apps and issues, and their hooks", "Limits of the reveal requests" and "The audit export" above have the rules and numbers (P-312).
- **ERASE-2a**: "Classifying a schema change" below: a migration that adds a column adds its class to the inventory (P-313).
- **DBSAFE**: `databases.lens_pending` marks masking views that are not built, on every way that drops them; the sweep of any server builds them. `ready` is read from the store and the migration lock, never from the memory of one server. An engine answers `CatalogSync` for every failure after a stored change, and `NotReady` only when nothing changed. An export ends after 60 seconds without progress (P-314). It is live before the data cluster goes on; T-741 is a step of that switch.
- **SDKSAFE**: the key set of the kit has a greatest age of 5 minutes and 10 more when it cannot be read (P-315); `sdk/node/README.md` has the rules.

Milestones after run 56: as after run 54.

Choices of run 57 (CISAFE, CTRLSAFE, CAPACITY, MCPDAV, EVT-B2, KEEPER, EVT-B3, UXWALK; provisional, `docs/digests/2027-01-10-run57.md`):

- **Migration 0106** (KEEPER): a partial index on the deployments of always-on apps, made while the table is in use. The release before ignores it.
- **EVT-B2 and EVT-B3**: the switch of events stays off until the delivery (R-6c) asks the binding itself before each call. Section 16 and 17 of `docs/design-proposals/2026-12-22-app-events.md` have the rules and numbers (P-316).
- **KEEPER**: "Always-on apps" above has the times. The setting stays off until LR-5b and its test on staging (P-317).
- **MCPDAV**: the hints of each tool stand in `contracts/mcp/tools.yaml`; a test compares them with the operation (P-318).
- **CAPACITY**: a request that grows must pass `deploy/staging/tests/capacity.sh`. With `DATA_CLUSTER=on` that test fails on purpose: larger servers come first (question 69).
- **UXWALK**: `docs/ux/design-system.md`, sections 3, 4.0 and 4.4, has the rules.

Milestones after run 57: as after run 54; of R-6 also R-6b2 and R-6b3 are built, and of the long-running apps LR-5a.

Choices of run 58 (SERVSAFE, ALWAYSON, UXWALK2; provisional, `docs/digests/2027-01-11-run58.md`):

- **No migration.** The next free number is still 0107.
- **SERVSAFE**: a new setting goes into `crates/ruum-server/env-names.txt` and is read with `ruum_core::process::setting`; new background work is a worker of the server (`Workers`), and a loop over apps asks `Rounds` before each round. Work that goes on without its request is counted, so that the stop waits for it.
- **ALWAYSON** (LR-5b): "Always-on apps" above. The setting stays off until T-792, T-793 and the check on staging are done (P-319).
- **UXWALK2**: `docs/ux/design-system.md`, sections 3 and 4.14, has the rules for the way back and for a page that failed.
- **Names**: a refused name has `details.field` and `details.reason`; a new reason needs its words in `error.name_refused`.

Milestones after run 58: as after run 57, and of the long-running apps LR-5b, behind its setting.

Choices of run 59 (ALWAYSON2, EVTC, AUTOBACK, EVTF1; provisional, `docs/digests/2027-01-12-run59.md`):

- **Migrations 0107** (ALWAYSON2: since when a release waits for its place), **0108 and 0109** (AUTOBACK: the suggestion on a watch, and the people in the counts of the gateway). Expand only: the release before does not read or write the new columns. The next free number is 0110.
- **ALWAYSON2** (LR-5c): "Always-on apps" above. Every rollback passes, and the app then waits for its place (P-320). The setting stays off until T-793, T-806 and the check on staging are done.
- **EVTC** (R-6c): section 18 of `docs/design-proposals/2026-12-22-app-events.md` has the rules, the numbers and the list for the switch (question 78).
- **AUTOBACK** (W-3s, W-3e, T-771): "Automatic rollback as built" above (P-321). A new implementation of `DatabaseEngine` must write `answers`.
- **EVTF1** (R-6f1): section 20 of the same design page. The copies of the SDK in the gallery come from `npm run vendor`.
- **A refused plan limit** names itself in `details.limit`; `details.max` is the number.

Milestones after run 59: of R-6 also R-6c and R-6f1 are built, behind the switch; of the long-running apps LR-5c, behind its setting; of the automatic rollback W-3s and W-3e.

Migrations go through the queue: 0011 is the only migration of the step; a change during step 3
is made in place by a migration task (it is not released), as in step 2.

## Classifying a schema change

[The account inventory](account-inventory.json) lists every table and column in `migrations/`
under `"tables"`, with a column class and a proposed account-deletion disposition. The classes
and dispositions are a design proposal only; the owner has not yet decided on them, and nothing
in the inventory is a promise or implemented deletion behavior.

Update [the account inventory](account-inventory.json) in the same change as any migration that
adds, renames, or removes a table or column. Give each table a proposed disposition describing
how account closure would treat its rows, including shared data and dependent copies. Put each
column in exactly one class:

| Class | What the column stores |
| --- | --- |
| `direct` | A personal detail such as an email address, display name, or client IP. |
| `id` | A person, owned agent, or linkable subject identifier, including a visit pseudonym. |
| `embedded` | Content that can name someone, including text, JSON, arrays, and encoded payloads. |
| `none` | No person in the value itself. Ordinary object references still matter when purging their parent. |

Set each table's summary `"class"` to the first class in the table above that one of its columns
has. Look at the code that writes a column, not only at its name. When in doubt, choose the class
that says the column may hold a person. For some columns the choice is less clear:

- A hash of content (a statement, a request, a file, an archive, a password that someone chose)
  has the class of that content, because a known text can be compared with it: `embedded`. The
  same holds for a keyed hash.
- A hash of an identifier of a person is `id`. A hash of a random secret, such as a token, is `none`.
- A list of fixed codes, a count or a time is `none`.
- `tenant_id` is `none`: it names a space. The disposition of `tenants` covers the personal space.
  The ID of a personal space belongs to one person, so account deletion treats it as an `id`.

Change the entry when its column gets a new name or goes away. Add a marker and a control in
`crates/ruum-testkit/tests/account_inventory` when a migration adds a new kind of store or
encoding. With the test database configured, this command checks the migrated schema and the
fixture:

```sh
cargo test -p ruum-testkit --test account_inventory
```

It names each table and column that has no entry, and each entry without a table or column.

## Open questions

All 24 questions of `ruum-server-wt/panel/step3-open.md` have a provisional answer in
`docs/decisions/0006-step3-spec.md` (numbered as in the panel file; the short list that this page
had before is gone). Four of them are decisions for the person, written as decision briefs at the
end of 0006: the Public Suffix List request (15), plan limits (16), who the platform admins are
(17), publishing the SDKs to npm (18), plus the approval of the new binaries and dependencies
(Railpack, a Docker API client, OTLP and tonic; design 18.4).
