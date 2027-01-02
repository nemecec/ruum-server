# The app contracts

DRAFT for review (step 3 specify phase, `docs/STEP3.md`). Design: `docs/DESIGN.md`, sections 9.1
to 9.10.

A web app is a typed node of type `webapp` (provider `ruum.webapp`). People and agents manage it
through the REST API (`contracts/openapi.yaml`, tag `apps`). The files here are the two other
sides of an app:

| File | Who talks to whom |
|---|---|
| `gateway.openapi.yaml` | A browser and the **app gateway**, on every app origin (`https://<app>.<tenant>.ruumapps.net`, previews, custom domains): the access check before a request reaches the app, sign-in on the app origin, the paths under `/.ruum/` (browser script, frontend telemetry, the report widget). |
| `runtime.openapi.yaml` | A **running app** and the platform, at `http://ruum.internal` inside the sandbox: who the app is, the holders of an app role, the token exchange to act for the signed-in user, reads of bound files, publishing events. |
| `user-token.schema.json` | The claims of the `Ruum-User` token that the gateway adds to every request (design 9.4: the design calls the header `Platform-User`). The same token format identifies calls from other apps and partners. |
| `delegated-token.schema.json` | The claims of the token that `exchangeAppUserToken` returns: the app acts for the signed-in user at `ruum.internal` for 5 minutes (design 9.4). |
| `binding-token.schema.json` | The claims of the token that `issueBindingToken` returns: the app calls an external API of another app of its tenant through the app gateway, for 60 seconds (design 9.10). |
| `event.schema.json` | The body of the request that delivers an event to an app, and the fields of Ruum's own events (design 9.10; Ruum's own events are not built yet). |
| `../manifests/app.schema.json` | `app.yaml`, the manifest in the deployment archive. |

## The three origins

| Origin | Serves | Cookies |
|---|---|---|
| `ruum.space` (laptop `ruum.localhost`) | the web UI, the REST API, MCP, sign-in | `ruum_session` (HttpOnly) |
| `<app>.<tenant>.ruumapps.net` (laptop `*.ruumapps.localhost`) | apps through the app gateway | `__Host-ruum_app` per app origin (a session ID) |
| `<id>.content.ruumapps.net` | downloads and previews of user files | none |
| `ruum.space/report` (paths `/.ruum-report/v1/`) | the report page: the consent step of the report widget, where app code cannot script it | `__Host-ruum_report` (15 minutes, one report) |

`ruumapps.net` is a separate registered domain with `*.ruumapps.net` on the Public Suffix List,
so every app origin is its own site (design 9.5, decision 1). The tenant slug `content` (and the
other reserved slugs of `docs/STEP3.md`) is never given to a tenant.

## Rules

- **Clients are open to later steps.** Apps and the SDK ignore claims they do not know, accept
  new `sub` prefixes, and check only the signature, `iss`
  (`RUUM_ISSUER`), `aud` (`RUUM_AUDIENCE`), `typ`, `env` (`RUUM_ENV`) and `exp`. The issuer is the
  instance's origin, so a self-hosted instance (design 7.5) issues valid tokens. A later step
  may add values of `actor`. The SDK refuses a token with an `actor` it does not know, unless the
  app sets `allowUnknownActors`; such an app treats that visitor like `anonymous`.
- **The keys come from the runtime.** The gateway's public key set is the file
  `RUUM_APP_JWKS_FILE` in the sandbox (`/var/run/ruum/app-jwks.json`, `runtime.openapi.yaml`). The
  runtime writes it again when the keys rotate; an app needs no network path for it.
- **Previews have their own audience.** A preview's user token has
  `aud: app:<app-id>/preview/<deployment-id>` and `env: preview`; the live app refuses it, and
  `exchangeAppUserToken` refuses a token whose `aud` or `env` does not match the caller.
- **The gateway's cookies and credentials never reach the app**: `__Host-ruum_app`
  and every other `ruum` cookie are removed from `Cookie`, partner keys and agent tokens from
  `Authorization`; an app's `Set-Cookie` for a `ruum` name is dropped. The internal gateway
  removes the caller's workload token before it forwards an app-to-app call.

- **A visitor without sign-in has a new ID for each request.** Ruum sets no cookie for a visit (card
  CONSENT-1), so `sub` is `anonymous:<id>` with another ID each time. Read `actor: anonymous` (the
  SDK: `user.anonymous`), and never keep something under such a `sub`. An app that must know a
  visitor again without sign-in sets a cookie of its own. Its author is responsible for that cookie
  and for asking visitors first where the law wants it.
- **The "Report a problem" button is a form** to the app's own origin. An app with a
  `Content-Security-Policy` needs `form-action 'self'`; `form-action 'none'` blocks the button.
- **The gateway decides who may use the app.** An app gets only requests that passed the check
  of `use` (or of `open_preview` for a preview), with a fresh `Ruum-User` token. Incoming `Ruum-*`
  headers are always removed first.
- **An app has no credentials in its archive.** Secrets come from OpenBao as environment
  variables; databases through bindings with short-lived roles; the runtime API with a workload
  token that the runtime mounts and renews.
- **An app reaches only what its bindings allow.** Network policy (Cilium in production, a Docker
  network and the egress proxy on the laptop) allows the internal gateway, the bound databases,
  the bound apps and the egress proxy; nothing else.
- **A call to another app can fail after the called app acted.** The internal gateway
  (`http://<binding>.<api>.ruum.internal`) records every call. When the called app answered but
  the platform could not record the call, the caller gets `503 unavailable` in place of the
  answer, with the message "its effect in the called app is unknown". The called app may have
  done the work. Retry such a call only when it is idempotent (a read, or a write that gives
  the same result again), or when the called API takes an idempotency key and the retry sends
  the same key. Two other errors come from the gateway, not from the called app: an answer
  over the size cap is `502 unavailable` with `hint: response_too_large`, and a call past its
  deadline is `504 unavailable` with `hint: upstream_timeout`. For these two, `hint` is a
  token that names the reason; it is not a next step as in other errors. The called app may
  also have acted in these two cases.
- **A called app that sleeps is woken.** An app with a server runtime scales to zero when no one
  uses it. A call through the internal gateway wakes it and waits until it listens, within the
  call's deadline (30 s), as the app gateway does for a visitor. When the app is not up by the
  deadline, the caller gets `503 unavailable` ("the called app is starting", with
  `Retry-After`) or `504 unavailable` with `hint: upstream_timeout`. Give a call to another
  app a client timeout longer than the deadline, for example 35 s.
- **The path of a scheduled job is an ordinary path.** The scheduler sends `POST <path>` (`jobs` in
  `app.yaml`) with a `Ruum-User` whose `actor` is `app` and whose `sub` is the app itself (the same value
  as `aud`), without `api`, `scopes`, `on_behalf_of` and `chain`. Everybody who may use the app can
  call the same path, with their own token. So the app checks the caller in the handler of each
  job and refuses all others: `isOwnJob(user)` of the Node SDK, or the same rule in another
  language. `actor: app` alone is not enough: a call from another app has it too, with that app's
  `sub`.
- **The path of a subscription is an ordinary path too.** (Behind a switch of the server that is off.) Ruum sends
  `POST <path>` (`events.subscribes` in `app.yaml`) with the body of `event.schema.json` and a `Ruum-User`
  whose `actor` is `event`. Everybody who may use the app can call the same path with their own token. So
  the app first checks the token, then the body, and refuses all others (`events.receive` of the Node SDK does it):
  1. The token is good, and `actor` is `event`.
  2. `event.binding` and `event.subscription` are the `binding` and the `topic` of the entry in `app.yaml` that this
     path belongs to, letter for letter, also for a pattern (`orders.*`). So the token of one subscription is no
     good at the path of another one, also when both match the topic.
  3. `event.body_sha256` is the SHA-256 of the body: of the exact bytes as they came, before they are parsed or changed,
     as 64 lowercase hexadecimal digits. Limit the size of the body first (256 KiB of content and 16 KiB for the
     fields of Ruum), and compare in constant time. **Refuse a token without a digest.**
  4. `event.id` and `event.topic` are those of the body.

  Each try has a token and a digest of its own, because `attempt` and `replay` are in the body. Put no token, digest or
  content into a log or an answer. `subscription` and `body_sha256` came before events were turned on anywhere, so there
  is no older form of this token to accept. The topic alone does not say who sent the event, although a new `events`
  API cannot have the name `node` or `version`, the first words of Ruum's own topics. An event of Ruum itself has `sub` `platform:ruum` in the token. An SDK that does not know this `actor` refuses the token.
- **An event is information, not a call of an API.** Its token has no `api`, no `scopes` and no role, and
  `sub` is the app that published it (or `platform:ruum`). `on_behalf_of` says who caused the event; it
  gives no right to act for that person, and `exchangeAppUserToken` refuses the token.
- **An event can come more than once, and in another order.** Delivery is at least once. The `id` is the same in
  each try and each replay: keep the IDs that you handled, in the same transaction as the work, and
  answer a repeat with `2xx`. Compare `at`, or `revision` for changes of one file or folder, when the
  order matters. Answer within 30 s with `2xx`; every other answer, also a redirect, is a failure. Ruum
  tries again up to 10 times in about 23 hours, and then keeps the event as a dead letter for 14 days, where a person
  can send it again or delete it. `Retry-After` in seconds on `429` and `503` is respected, up to 1 hour. At most 64 KiB of
  the answer are read.
- **A repeat is normal, not rare.** It comes when your answer got lost, when a server of Ruum stopped while your app
  worked, and when your app answered after the 30 s, though it did the work. Two requests with the same `id` can even
  overlap: the second one can come while your app still works on the first. So let the database decide: insert the `id`
  into a table with a unique key and do the work in the same transaction; when the insert finds the row, answer `2xx`.
  For work outside the database (an e-mail, a payment) give the `id` to the other service as its idempotency key.
  Keep the IDs for 30 days. Ruum sends an ID for the last time less than 30 days after the event was published: a person can send a
  dead letter again until the event is 21 days old, and then it waits at most 7 days.
- **A person can send events again**: dead letters (`redeliverAppEvents`), or the events of a time range of the last 7 days that your app
  got before (`replayAppEvents`; `replay` is then `true` in the body). The `id` and `at` stay the same, and `attempt` starts at 1 again. So
  an app that handles each `id` once loses nothing and does nothing twice. Events from before the present binding do not come again: a
  release that changes the binding, for example by one more scope, starts a new one. `listAppEventSubscriptions` and `listAppEventDeliveries` show what was not
  delivered and why, never the content.
- **Five different events that fail one after the other pause the subscription.** Ruum then tries one event at a time,
  after 30 s and up to an hour, until one succeeds. An app that does not start is tried as rarely. Nothing is lost
  within 7 days.
- **Only the present binding counts.** Ruum asks for the binding and its scope before each request. When the binding
  ends, or loses the scope, waiting events are not delivered. When the app gets a binding again, or a release
  changes the scopes or the target of the binding, it gets the events that are published after that, and none from
  before. A release that leaves the binding as it is loses nothing.
- **"A file was added" is three topics**: `node.created` (a new file), `node.copied` and `node.moved`. A
  change of a folder is one event for the folder, not one for each file in it.
- **A publisher sends an `Idempotency-Key`.** After a `503`, or when no answer came, it is unknown whether Ruum
  has the event: send it again with the same key. Only a `503` with the hint `event_not_stored` says that
  Ruum does not have it; the repeat is the same. After a restore of Ruum's database from a backup, the
  events that were accepted after the backup are lost.
- **App tokens never work against the REST API** (another `aud` and `typ`), and API tokens never
  work against the runtime API.

## Binding paths

A binding's `node` in `app.yaml` is a path relative to the app **node**, an absolute path in the
tenant (`/Photos/Garden`), or `node:<uuid>`. The app node is not the folder that holds the app's
files:

- An app made in the web UI from a folder is a node **inside** that folder. The app `orders`
  made from the folder `/Shop/orders` is the node `/Shop/orders/orders`.
- In a relative path, `..` is the folder that holds the app node, and `../..` is the folder
  above it.
- An API binding targets the called app's **node**, not its folder.

Example: the apps `orders` and `billing` were made in the web UI from the folders
`/Shop/orders` and `/Shop/billing`. The app nodes are `/Shop/orders/orders` and
`/Shop/billing/billing`. In the `app.yaml` of `orders`:

```yaml
bindings:
  billing:
    node: ../../billing/billing   # from /Shop/orders/orders: up to /Shop, then billing/billing
    api: invoices
    scopes: [invoices.read]
```

The absolute path `/Shop/billing/billing` gives the same node.

When a binding is refused at deploy time, the error is always `403 permission_denied` with
`hint: binding_not_allowed` and `error.details.binding`. The answer is the same for every
cause, by design: a path that does not resolve, a node that does not exist or that the deployer
cannot see, a node in another tenant or in the trash, a link, or a deployer without the role on
the target. The same answer for each cause means that the error does not tell which nodes exist.
So when you get this error, check each of these: the path from the app node (count the `..`),
the target app's node (not its folder), and your own role on the target.
