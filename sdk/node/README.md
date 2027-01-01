# The Ruum SDK for Node

Three small packages for apps that run on Ruum (card O-5, `docs/STEP3.md`):

| Package | What it does |
|---|---|
| `@ruum/app` | Checks the `Ruum-User` token that the gateway sends with every request. Tells a scheduled job from a person (`isOwnJob`). Publishes and receives events (`events`, not turned on yet). Helpers for Express and `node:http`. Reads the app's workload token for `ruum.internal`. Dev mode and the `ruum-dev-token` CLI. |
| `@ruum/log` | Structured logs: message templates with named fields, one JSON object per line on stdout. |
| `@ruum/eslint-plugin` | The lint rule `ruum/no-secret-log-fields`. |

`@ruum/app` and `@ruum/log` have no runtime dependencies (Ed25519 comes from `node:crypto`).
Node 22 or later. ESM only.

Publishing to npm is a person's step (decision 0006 E-4). Until then the packages are vendored.

## Install as vendored files

Gallery templates and apps copy the built packages into their own tree:

```sh
cd sdk/node && npm ci && npm run build
# copy into the app (for example into vendor/)
mkdir -p my-app/vendor/@ruum
for p in app log eslint-plugin; do
  mkdir -p my-app/vendor/@ruum/$p
  cp -R packages/$p/package.json packages/$p/dist my-app/vendor/@ruum/$p/
done
```

Then in the app's `package.json`:

```json
{
  "dependencies": {
    "@ruum/app": "file:vendor/@ruum/app",
    "@ruum/log": "file:vendor/@ruum/log"
  },
  "devDependencies": {
    "@ruum/eslint-plugin": "file:vendor/@ruum/eslint-plugin"
  }
}
```

Copy only `package.json` and `dist/src/` (the tests in `dist/test/` are not needed).

### After an update of the copies

An app goes on working without a change of its code. The author can see these differences:

- **Anonymous visitors:** a token with `actor: anonymous` is anonymous whatever its `sub` is, so an
  app without `allowAnonymous` answers `401`. `ruum-dev-token mint --actor anonymous` makes such a
  visitor.
- **Key set from the URL** (an app with `RUUM_APP_JWKS_FILE` sees no change): the app fetches it
  again every 5 minutes, and refuses tokens after 15 minutes without a good fetch. The fetch sends
  the credentials of `HTTPS_PROXY` to the proxy.
- **Configuration:** a negative or not finite `minRefreshMs` is a start-up error.
- **Logs:** a `Buffer` or a typed array is `[binary]`, and a very long template that is not a string
  is `[too long]`. A nested object given to `child()` is copied: a later change of it is not logged.
- **Lint:** the rule finds more forms, so `eslint` can report lines that passed before. It reports
  every `RUUM_BINDING_*`, also one without a password: log the name of the binding instead.

## The environment

The Ruum runtime sets these variables in the app's sandbox:

| Variable | Meaning |
|---|---|
| `RUUM_ISSUER` | The origin of the Ruum instance (`https://ruum.space`). The token's `iss` must equal it. |
| `RUUM_AUDIENCE` | `app:<app-id>`, or for a preview `app:<app-id>/preview/<deployment-id>`. The token's `aud` must equal it exactly. |
| `RUUM_ENV` | `live` or `preview`. The token's `env` must equal it. |
| `RUUM_TOKEN_FILE` | The workload token file (default `/var/run/ruum/token`). |
| `RUUM_APP_JWKS_FILE` | The file with the gateway's public key set (`/var/run/ruum/app-jwks.json`). The runtime writes it again when the keys rotate. Without the variable the SDK fetches `<RUUM_ISSUER>/.well-known/app-jwks.json` over HTTPS. |
| `HTTPS_PROXY` | The egress proxy. The key set fetch goes through it. |

A missing `RUUM_ISSUER`, `RUUM_AUDIENCE` or `RUUM_ENV` is a start-up error (`RuumConfigError`).
The SDK never falls back to "accept every token".

## The database, restarts and releases

A binding to a database gives the app `RUUM_BINDING_<NAME>`, a connection URL. Nothing has to be renewed
by the app, but it must bear a restart:

- **Read the URL once, at the start.** It does not change while the app runs. Its password lives for a
  day, and Ruum starts a busy app again about once a day, before the password ends. Requests wait for
  the new start. Keep nothing in memory that must survive it.
- **Let clients of a WebSocket or a stream connect again** after a close, with a short random wait.
- **Give the pool an error handler.** Without one, an idle connection that ends stops a Node app:

  ```js
  const pool = new pg.Pool({ connectionString: process.env.RUUM_BINDING_DB, max: 5 });
  pool.on("error", () => {}); // the pool opens a new connection for the next query
  ```

- **After a publish the old and the new version can run at the same time** for a short time, each with a
  database role of its own. Do not write the role name of the URL into a migration, a grant or a row
  policy, and use a lock in the database for work that only one of them may do.

More: `docs/STEP3.md`, "The database password of an instance".

## Check the visitor (`@ruum/app`)

With Express:

```js
import express from "express";
import { ruumUser } from "@ruum/app";

const app = express();
app.use(ruumUser()); // reads the environment now: a missing variable stops the app here
app.get("/", (req, res) => {
  if (!req.ruumUser.roles.includes("approver")) return res.status(403).end();
  res.send(`hello ${req.ruumUser.sub}`);
});
```

With plain `node:http`:

```js
import http from "node:http";
import { withRuumUser } from "@ruum/app";

http.createServer(withRuumUser((req, res, user) => res.end(`hello ${user.sub}`))).listen(8080);
```

Without a framework, make one verifier at start-up (a missing variable fails there, not on the
first request) and keep it:

```js
import { UserTokenVerifier, configFromEnv, RuumTokenError } from "@ruum/app";

const verifier = new UserTokenVerifier(configFromEnv()); // at start-up

try {
  const user = await verifier.verify(req.headers["ruum-user"]);
} catch (e) {
  if (e instanceof RuumTokenError) console.log(e.reason); // for example "wrong_audience"
}
```

`verifyUserToken(token)` does the same with one verifier made on the first call.
`verifyUserToken(token, config)` keeps one verifier per `config` object: make the object once, never
in the request handler. A verifier copies the issuer, audience and env when it is made; a later
change to the config object has no effect. For another configuration, make a new verifier.

A request without `Ruum-User`, or with a refused token, gets `401` with
`{"error":{"code":"unauthenticated",...}}`. Identity comes only from `Ruum-User`; the helpers never
read `X-Forwarded-User`, `Authorization` or any other header for it.

A public app lets in visitors without sign-in with `ruumUser({ allowAnonymous: true })`. The
gateway still sends a token for them (`actor: anonymous`, `sub: anonymous:<id>`), so the header is
still required; `user.anonymous` is `true` when `actor` is `"anonymous"` or `sub` starts with
`"anonymous:"`. The ID is new for each request, because Ruum sets no cookie for a
visit: never keep anything under it. To know such a visitor again (a basket), set a cookie of your
own; you decide whether you must ask the visitor first.

The user object: `sub`, `tenant`, `roles`, `node_roles`, `actor`, `actorKnown`, `anonymous`, and
when present `name`, `email`, `locale`, `on_behalf_of`, plus `claims` (all claims, read-only).
Do not keep your own copy of roles: the gateway makes a new token for each request.

### Scheduled jobs: check the caller

A job (`jobs` in `app.yaml`) is a `POST` without a body from Ruum's scheduler to a path of the app.
**That path is an ordinary path: everybody who may use the app can call it.** So the handler of each
job must check that the call comes from the scheduler, with `isOwnJob(user)`:

```js
import http from "node:http";
import { isOwnJob, withRuumUser } from "@ruum/app";

http.createServer(withRuumUser(async (req, res, user) => {
  if (req.method === "POST" && req.url === "/jobs/report") {
    if (!isOwnJob(user)) {
      res.statusCode = 403;
      return res.end();
    }
    await writeReport();
    return res.end("ok"); // a 2xx answer: the run succeeded
  }
  // ...
})).listen(8080);
```

`isOwnJob` is `true` only for a verified token whose `actor` is `app` and whose `sub` is this app itself
(the value of `aud`), without `api`, `scopes`, `on_behalf_of` and `chain`. It is `false` for people,
agents, visitors, partners and other apps. `user.actor === "app"` alone is not enough: other apps
have it too. Previews run no jobs, so it is always `false` in a preview, and with the
settings of "Dev mode" below, which are those of a preview. To test the work of a job, put it in a function of its own and call that function.

A run ends at the job's timeout (60 s when the job names none), and the platform starts a due time
at most once: a run that failed or got lost is not repeated. Code that works on after the timeout is not
stopped, and the next run may overlap with it. So write a job that does what is left to do, not
one that counts on every run.

### What the check refuses, and why

The checks run in this order. Each refusal throws `RuumTokenError` with one `reason`. The message
never holds the token, a key or a claim value.

| Check | Reason | Why |
|---|---|---|
| A string, at most 8192 characters | `missing`, `malformed`, `too_large` | Bounds the work for junk input. |
| Three base64url parts, canonical, no padding | `malformed` | One token has one spelling. |
| Header: strict JSON, no duplicate key | `bad_header` | |
| `alg` is exactly `EdDSA` | `alg_not_allowed` | `none`, `HS256` (the public key used as an HMAC secret), `RS256` and a missing `alg` are refused. |
| No `jku`, `jwk`, `x5u`, `x5c`, `crit` in the header; `typ`, if present, is `JWT`; a `kid` | `bad_header` | A token never chooses its own key. These members are never followed. |
| The `kid` is in the key set | `unknown_kid` | An unknown `kid` refreshes the key set at most once per 30 s (a file: 5 s); so a flood of made-up `kid`s cannot make the app fetch in a loop. A URL key set also refreshes after 5 min (`maxAgeMs`). Do not set `maxAgeMs` to 0 or close to it: each lookup then fetches, also for a made-up `kid`. |
| The Ed25519 signature | `bad_signature` | Also refuses claims swapped from another token. |
| Claims: strict JSON, no duplicate key | `duplicate_claim` | `"aud"` twice could mean one thing to `JSON.parse` (the last) and another to a different reader. The SDK refuses; it never picks one. |
| `iss` = `RUUM_ISSUER` | `wrong_issuer` | |
| `aud` = `RUUM_AUDIENCE`, exact string | `wrong_audience` | Another app's token, a preview token at the live app and a live token at the preview are refused. Never a prefix match. |
| `typ` = `app_user` | `wrong_type` | The gateway's sealed state and delegated tokens have other types. |
| `env` = `RUUM_ENV` | `wrong_env` | |
| `iat` and `exp` are integers | `bad_time` | A token without `iat` passed the first spike app (decision 0006 G point 2). |
| `exp` after now (no leeway) | `expired` | |
| `exp - iat` from 1 to 60 s | `lifetime_too_long` | The contract's longest life. |
| `iat` at most 5 s in the future | `issued_in_future` | The clock skew between the gateway and the app (`CLOCK_SKEW_SECONDS` = 5, as the test kit's reference verifier). |
| The known claims match `user-token.schema.json`: `sub`, `tenant`, `actor`, `roles` (each `^[a-z][a-z0-9_]{0,31}$`), `node_roles` (`view`, `comment`, `edit` or `manage`), `jti`, and when present `name`, `email`, `locale`, `on_behalf_of` (`pairwise:<id>`), `chain` (at most 3 `app:<id>`), `scopes` (strings) | `bad_claims` | The same rules as the test kit's reference verifier. |

Unknown claims and unknown `sub` prefixes are accepted (the contract is open for later steps). An
unknown `actor` is refused by default (`unknown_actor`, the last check), so a new kind of visitor
never gets into an app that was not made for it. To accept such tokens, set
`allowUnknownActors: true` in the configuration or in the options of `ruumUser` and
`withRuumUser`. `user.actorKnown` is then `false` for them: treat them like `anonymous` for your
own decisions. The token of an event (`actor: event`) is refused in every case: only
`events.receive` takes it.

### The key set

The SDK takes the gateway's key set from, in this order: a key set given in code (tests), the file
`RUUM_APP_JWKS_FILE` (the way in a sandbox, which has no route to the platform), or an HTTPS GET of
`<RUUM_ISSUER>/.well-known/app-jwks.json`. Only Ed25519 public keys with a `kid` are kept (at most
16; a key set is at most 64 KiB).

The SDK reads the file at start and again when it checks a token and the last read is 5 s old or
more. So a new key works, and a key that left the file stops, without a restart of the app. A file
that is broken or has no usable key changes nothing: the last good set stays. A file that is
missing or not JSON at start is a start-up error.

The SDK fetches a URL key set on an unknown `kid` (at most once per 30 s, `minRefreshMs`) and
also refreshes cached keys when the last successful fetch is 5 minutes old (`maxAgeMs`, default
`DEFAULT_MAX_AGE_MS`), so a key that the platform no longer publishes stops being trusted within
5 minutes. If a refresh fails, the last good key set stays usable for a 10-minute grace period past
`maxAgeMs` (`staleGraceMs`, default `DEFAULT_STALE_GRACE_MS`; 15 minutes total from the last good
fetch) while retries continue at most every 30 s, so a short network failure does not sign visitors
out. Past that grace period, or if the first fetch fails, every token is refused (`unknown_kid`)
until a later refresh succeeds: the SDK fails closed. The two times are provisional.

The proxy support is made for the Ruum egress proxy: the SDK does not read `NO_PROXY`, and sends
`Proxy-Authorization: Basic` when the `HTTPS_PROXY` URL holds credentials.

Node 22's built-in `fetch` ignores `HTTPS_PROXY` unless the process runs with
`NODE_USE_ENV_PROXY=1`. So the SDK does not use `fetch` for the key set: it opens an HTTP `CONNECT`
tunnel through `HTTPS_PROXY` itself and speaks TLS to the issuer inside it, with normal certificate
checks.

## The workload token (`@ruum/app`)

```js
import { runtimeFetch, readWorkloadToken } from "@ruum/app";

const self = await (await runtimeFetch("/v1/self")).json(); // http://ruum.internal/v1/self
```

`readWorkloadToken()` reads `RUUM_TOKEN_FILE` fresh on every call (the runtime renews it).
`runtimeFetch` and `workloadAuthHeaders(url)` add `Authorization: Bearer <token>` only for
`ruum.internal` and its sub-domains, and refuse any other host before anything is sent.
`runtimeFetch` does not follow redirects.

**Read the token file at each use.** A workload token is valid for 15 minutes. The runtime
writes a new token into the same file every 5 minutes while the app runs, and each start of
the app (also after a scale to zero) gets a new token. So the token in the file is normally
valid for 9 more minutes or longer. Never keep the token in a variable from the start of the
app: after 15 minutes the runtime API refuses it with `401`. Without the SDK, read the file
(`RUUM_TOKEN_FILE`) for each request, as `readWorkloadToken()` does.

## Events between apps (`@ruum/app`)

> **Events are not turned on yet.** Until then a deploy refuses a manifest with `events`, or with an API of
> `protocol: events` (`409 runtime_not_ready`), and `events.publish` fails with the status `501`. This section is for
> people who want to see how the code will look. Everything here can still change.

An app publishes an event to a topic. Ruum keeps it and sends it to each app that subscribes, **at least once** and in no
promised order. A whole example, with its tables, is in `gallery/reference/events/`.

### Receive

**The path of a subscription is an ordinary path: everybody who may use the app can call it.** So use
`events.receive`, which accepts only a request with the token that Ruum signs for this one event, its exact body and this subscription:

```js
import http from "node:http";
import { events, withRuumUser } from "@ruum/app";

const onOrder = events.receive({
  binding: "shop",            // the same two values as in `events.subscribes` of app.yaml
  topic: "orders.created",    // or a pattern, as it is there: "orders.*"
  handle: async (event) => {
    await saveOrder(event);   // no error: done
  },
  onFailure: ({ status, reason, id }) => log.warn("event {eventId}: {reason} {status}", { eventId: id, reason, status }),
});
const app = withRuumUser(handler);

http.createServer((req, res) => (req.url === "/hooks/order" ? onOrder(req, res) : app(req, res))).listen(8080);
```

- Put it **before** `withRuumUser` or `ruumUser`, which refuse the token of an event, also with `allowUnknownActors`. With Express:
  `expressApp.post("/hooks/order", onOrder)` before `expressApp.use(ruumUser())` and before `express.json()`.
- Give each subscription a path and a helper of its own, with the `topic` letter for letter as in `app.yaml`. A helper for
  `orders.created` refuses the events of a subscription to `orders.*`, and the other way round.
- Nothing between Ruum and the helper may change the body: its SHA-256 is in the token, over the bytes as they came.
- `event` has the fields of `contracts/apps/event.schema.json`. `event.data` comes from another app: check it as you check
  the input of a person. `event.on_behalf_of` is information. It gives no right to act for that person.
- To share one key set between the helpers, give each the same `verifier`.
- Only the live app gets events. So with the settings of "Dev mode", which are those of a preview, every
  event is refused. Put the work in a function of its own and test that.

The checks, in this order. The body is not read before the first seven have passed, and `handle` does not run before all
have passed.

| Check | Answer | `reason` |
|---|---|---|
| The method is `POST` | `405` | `wrong_method` |
| The token is good ("What the check refuses", above): signature, issuer, this app, `live`, its age | `401` | the reason of that table |
| `actor` is `event`: no person, no call of an API, no scheduled job | `403` | `not_an_event` |
| The token has the shape of an event: no API, scopes, roles or chain; an ID, a topic and a subscription | `401` | `bad_claims` |
| The token has the SHA-256 of its body | `401` | `no_body_digest` |
| The binding and the subscription in the token are those of this helper | `403` | `wrong_subscription` |
| Nothing has read the body before | `500` | `body_already_read` |
| The size is at most 272 KiB (256 KiB of content, and the fields that Ruum adds) | `413` | `body_too_large` |
| The SHA-256 of the body, as it came, is the one in the token | `403` | `body_changed` |
| The body is the event of the token: `id`, `topic`, `binding`, `source` and `on_behalf_of` are the same | `403` | `token_of_another_event` |
| The body has the form of an event (`event.schema.json`), and no field twice | `400` | `bad_body` |

Then `handle` runs, and how it ends decides what Ruum does:

| `handle` | Answer | What Ruum does |
|---|---|---|
| ends, with any value | `204` | **Done.** |
| throws an error | `500` | **Tries again** after 10 s, 30 s, 2 min and so on. After 10 failures in about 23 hours the event is a dead letter for 14 days, and a person can send it again. |
| throws `new RetryEventError(seconds)` | `503`, with `Retry-After` | **Tries again** after that time, at most 1 hour. It counts as a failure too. Without `seconds`, as for an error. |
| throws `new DropEventError()` | `204` | **Never again.** Ruum has no answer for "this can never work": every answer but `2xx` is tried again. So a dropped event counts as delivered. It is no dead letter, and nobody sees it in a list: write a record of your own. |
| takes longer than 30 s | none | **Tries again**, although your code goes on. |

- `wrong_subscription` again and again: `binding` or `topic` of the helper is not the one in `app.yaml`, or two subscriptions
  have one path.
- `body_changed` again and again: something in your app changes the body before the helper gets it.

An answer never has a body, and the SDK writes no log line. The reason never names a value of the token or of the body. `onFailure` hears of each request that did not end as
"done", after the answer, with your own error in `error`. Its message can hold content or personal data: log its `code`.
When five different events fail one after the other, Ruum sends only one event at a time until one succeeds.

### Drop a repeat

A repeat is normal. It comes when an answer got lost or came too late, and it can come **while the first request still runs**.
Let the database decide, with a unique key, in the same transaction as the work:

```sql
create table received_events (event_id uuid primary key, received_at timestamptz not null default now());
```

```js
await client.query("begin");
const first = await client.query(
  "insert into received_events (event_id) values ($1) on conflict (event_id) do nothing", [event.id]);
if (first.rowCount === 1) await doTheWork(client, event);
await client.query("commit"); // a repeat changes nothing, and ends as "done"
```

- Do not look with a `select` first: two requests can then both find nothing.
- Do not use `event.attempt` to find a repeat.
- For work outside the database (an e-mail, a payment) give `event.id` to the other service as its idempotency key.
- **Keep the IDs for at least 30 days**, better longer. An event can wait for 7 days, be a dead letter for 14 days, and be
  tried for days again after a person sent it again.

### Publish

```js
import { EventPublishError, events } from "@ruum/app";

await events.publish("orders.created", { order: "A-1042" }, { idempotencyKey: row.id });
// { event_id: "0194...", subscribers: 2 }
```

The topic is in `apis.<name>.topics` of the live `app.yaml`. An event has at most 256 KiB and 200 properties. For an event that a person
caused, give the token of `exchangeAppUserToken` as `delegatedToken`.

**Always give an `idempotencyKey`**: the ID of the row that the event is about (1 to 128 visible characters). Ruum keeps
it for 24 hours, and a repeat with the same key and content gives the first answer again. With a key the SDK sends the call
again by itself, at most 3 times in all, when no answer came or the server failed. **Without a key it never sends twice**, because that could make
two events.

Ruum cannot join this call with a transaction in your database. To lose nothing, write the event to a table in the
transaction of the work and publish it from there (`gallery/reference/events/publisher/outbox.js`).

Every failure of a call that was sent is an `EventPublishError` with `status`, `code`, `hint`, `retryAfterSeconds` and `stored`: `no` (Ruum surely does not have the
event) or `unknown`. `stored` is about the whole call: when no answer came to the first try and the second one got `429`, it is
`unknown`. The error never holds the content, the key or a token.

| `status` | What it means | What to do |
|---|---|---|
| `409`, code `idempotency_key_reused` | The key was used for another topic or other content | A fault in your code: two events have one key, or the content of a row changed. Do not send it again with this key. |
| `409`, hint `too_many_subscriptions` | More than 50 subscriptions match | Nobody got the event. Do not try again by itself; a person must end some subscriptions. |
| `429` | Too many events in this minute, or with the hint `event_storage_full` no room in the workspace | Keep the event in your table and try again after `retryAfterSeconds` **with the same key**, not in a loop. `event_storage_full` often means that an app that receives events is broken. |
| `501` | Events are not turned on | Nothing was stored, unless `stored` is `unknown`. Keep the event **and its key**, or do without it. Do not try again in a loop. |
| `503`, or `null` (no answer) | Unknown, unless `stored` is `no` | Try again later **with the same key**. Without a key, another try can make a second event. |

`400`, `403` and `413` say that the call itself is wrong: another try gives the same answer. `401` says that the token was
not good: try again later with the same key.

Some calls are never sent: a `RangeError` (more than 256 KiB) or a `TypeError` (a wrong topic, key or token, or content that is no JSON
object) comes again for the same call, so do not let such an event stop the ones behind it. A `WorkloadTokenError` (the app's own
token cannot be read) is not about the event: try again later.

## Logs (`@ruum/log`)

```js
import { log, createLogger } from "@ruum/log";

log.info("order {orderId} paid", { orderId: order.id });
const billing = createLogger({ fields: { component: "billing" } });
billing.warn("payment {paymentId} retried {attempt} times", { paymentId, attempt });
```

One line per call:

```json
{"time":"2026-11-19T10:00:00.000Z","severity_number":9,"severity_text":"INFO","template":"order {orderId} paid","fields":{"orderId":"o-1"}}
```

- The template is written as it is. No field value is put into it, so the platform classifies each
  field by its name, and the template holds no personal data. Write values as fields, never into
  the template string.
- Levels are OpenTelemetry severities: `trace` 1, `debug` 5, `info` 9, `warn` 13, `error` 17,
  `fatal` 21. The minimum level is `LOG_LEVEL` (default `info`).
- A field whose name is on the platform deny-list (`password`, `token`, `apiKey`, `cookie`,
  `session`, ... from `crates/ruum-core/src/telemetry/denylist.rs`) is written as
  `<hidden secret>`, at any depth. Its value is never read, also in `createLogger` and `child()`.
  `child()` takes the values of its fields when it is called; the fields of `createLogger` are read
  for each line. The platform's processor still decides; this is defence in depth. A test checks
  that the SDK's list equals the platform's.
- A string (including a non-string template or `bigint`) longer than 8192 characters is written as
  `[too long]` (`TOO_LONG`), never cut, so the platform redactor always sees whole values. Object
  keys longer than 8192 characters are omitted.
- Binary values (`Buffer`, typed arrays, `DataView`, `ArrayBuffer`, `SharedArrayBuffer`) are
  written as `[binary]` (`BINARY`), never as decimal byte maps.

## The lint rule (`@ruum/eslint-plugin`)

```js
// eslint.config.js
import ruum from "@ruum/eslint-plugin";

export default [
  { plugins: { ruum }, rules: { "ruum/no-secret-log-fields": "error" } },
];
```

The rule reports a call of `@ruum/log` (also aliased imports, namespace imports, `createLogger`
and `child`, including chained calls such as `createLogger().info(...)`) or `console.*` that logs:

- a field whose key is on the platform deny-list: `log.info("login", { password })`;
- a field whose key matches a secret of the app's manifest (`secrets` in the nearest `app.yaml`,
  in block or flow style, re-read when the file changes): `stripeKey` matches `STRIPE_KEY`;
- `process.env`, or `process.env.<NAME>` for a manifest secret, a denied name, `RUUM_SECRET_*`,
  `RUUM_BINDING_*`, `HTTPS_PROXY` or `HTTP_PROXY`.

It follows spread objects, computed keys that are string literals or plain template literals,
template literals, `+`, `JSON.stringify(...)`, `Buffer.from(...)`, optional chaining (`?.`),
TypeScript assertions (`!`, `as`, `satisfies`), local variables, destructuring from `process.env`
(including renamed properties, defaults and `...rest`), `const { env } = process` and
`import { env } from "node:process"`. Options:
`{ secrets: ["EXTRA_NAME"], manifest: false }` (`manifest: false` turns off the `app.yaml` lookup).

**What the rule cannot find:** static single-file analysis does not track values across modules,
function parameters, return values, values assigned after the declaration, nested destructuring
(`const { env: { KEY } } = process`), dynamic keys (`process.env[name]`, `{ [key]: value }`), loggers passed as arguments or wrapped by helper functions, a method
taken out of a logger (`const { info } = log`), a logger used above the line that makes it, the
environment by another name (`globalThis.process.env`, `import * as p from "node:process"`), a value
inside an object that is read later (`c.k`), a value given to any other function or `new`
(`encodeURIComponent(process.env.KEY)`, `new URL(process.env.KEY)`), or secret values
logged under unrelated field names without a local `process.env` link. `manifest` parsing reads
standard block and flow YAML under `secrets:` and does not resolve YAML anchors, a quoted
`"secrets"` key, multi-document streams or tab indentation. `@ruum/log` and the platform log redactor cover runtime output.

## Dev mode

Run and test an app on a laptop without the platform:

```sh
npx ruum-dev-token init                      # makes .ruum-dev/key.pem and .ruum-dev/jwks.json
export RUUM_ISSUER=http://localhost
export RUUM_APP_JWKS_FILE=$PWD/.ruum-dev/jwks.json
export RUUM_ENV=preview
export RUUM_AUDIENCE=app:0190b6c4-a00d-7cc1-9a4b-1f2e3d4c5b7d/preview/0190b6c4-a00d-7cc1-9a4b-0000000000d1
node server.js &
curl -H "Ruum-User: $(npx ruum-dev-token mint --aud "$RUUM_AUDIENCE" --roles member)" http://localhost:8080/
```

In code (tests):

```js
import { initDev, mintDevToken } from "@ruum/app/dev";

initDev();
const token = mintDevToken({ audience: process.env.RUUM_AUDIENCE, roles: ["member"] });
```

Passing `actor: "anonymous"` without `sub` (or `--actor anonymous` in `ruum-dev-token mint`)
defaults `sub` to `anonymous:<uuid>`; passing `sub: "anonymous:..."` without `actor` defaults
`actor` to `"anonymous"`.

- Dev mode refuses to run when `RUUM_ENV` is `live` or `NODE_ENV` is `production`.
- Its issuer is `http://localhost` (a port is allowed) or `http://127.0.0.1`. A real deployment's
  `RUUM_ISSUER` is an `https://` origin, so it refuses every dev token (`wrong_issuer`).
- The key stays in `.ruum-dev/` (mode 0600). The folder gets a `.gitignore` of `*`, so it is never
  committed.
- Dev mode refuses (`DevModeError`) a `.ruum-dev/` folder, key, `.gitignore` or `jwks.json` that is
  a symbolic link, so a checkout cannot make it put the key or write a file outside the folder.
- The key set in `.ruum-dev/jwks.json` marks its key as a dev key (`"ruum_dev": true`). A verifier
  whose `RUUM_ISSUER` is not `http://localhost` or `http://127.0.0.1` refuses to start with such a key
  set (`RuumConfigError`), and drops marked keys that appear in a key set later.
- Keep dev mode out of images: put `.ruum-dev/` in `.dockerignore` (`.gitignore` does not stop
  `COPY .`), and never set `RUUM_APP_JWKS_FILE` in a Dockerfile or a committed env file.

## Develop the SDK

```sh
cd sdk/node
npm ci
npm test         # tsc -b, then node --test on every package
npm run vectors  # writes testdata/user-tokens.json again
npm run vendor   # writes the copies in the gallery again; npm test fails when they are old
```

`testdata/user-tokens.json` holds user tokens in the gateway's format, signed with a test key made
from a phrase. `crates/ruum-gateway/tests/sdk_vectors.rs` signs the same claims with the gateway's
own signer and compares them byte for byte; the SDK's tests verify the same file. A change of the
gateway's token format fails one of the two.

Dev dependencies only: `typescript` 5.9, `@types/node` 24, `eslint` 9 (for `RuleTester`).
