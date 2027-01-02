# Design: events between apps (R-6) and the rest of the internal gateway (T-255)

> **Status: proposal of 2026-12-22, not decided and not built, except where a decision record says so.** Question 1 is answered: events run in Postgres and NATS goes (decision 0011-4).
> **Built: cards R-6a1 and R-6a2** (the contract and the texts; card EVT-A), **card R-6b1** (the store), **card R-6b2** (the subscriptions), **card R-6b3** (publishing), **card R-6c** (delivery), **card R-6d1** (dead letters, redelivery and replay) **and card R-6d2** (meters, alarms and budgets). The switch is off. Sections 14 to 20 say where they differ from this page.
> `docs/DESIGN.md` and `docs/STEP3.md` win where they differ. Card IDs are placeholders and numbers are first guesses.
> "Panel" files are the working files of the agents and are not in this repository. The steps that show how an
> open security fault can be used were left out here; they are in the panel copy.

Date 2026-12-22. Read on `origin/main` = `3ab39b5a`. No code was written, built, run or measured.
Branch `s3/r-5` (`cb05a1dc`, accepted, not on main) was read too, because R-6 should stand on it.
A second engineer checked and corrected this file on the same day: section 13, "Critic", lists each change.
Every number here is **provisional**. A number is a first guess unless a source is named.

## 0. The answer in short

| Question | Choice |
|---|---|
| NATS JetStream or Postgres | **Postgres.** The same leased-row method that R-5, the mail outbox and the provider deliveries use. NATS stays out until a measured limit asks for it (2.4) |
| Guarantee | **At least once** for each subscription that is active when the event is accepted. No order promise. A stable event ID, so that the receiver can drop repeats |
| Failure | 10 attempts in about 23 hours, then a visible dead letter. When 5 different events fail in a row, the receiver is paused and burns no attempts |
| Replay | Dead letters, or a time range of the last 7 days, for one subscription, by a person with `manage` |
| Isolation | `tenant_id` and row-level security on each table; the binding is checked again before each delivery |
| Retries of direct calls | One more try, only for `GET`, `HEAD`, `OPTIONS`, only when the connection failed before an answer |
| Circuit breaking | Per caller, binding and API, in each runtime API replica (card G-3h, after the security fix G-3e) |
| Streaming | Yes, for answers, when the called API says so in its manifest |
| WebSockets between apps | Designed here; build when a first app needs it |

Two defects in today's code came up. Both are confirmed by reading and are fixed by cards below:

- **EVT-1 (High, security).** `crates/ruum-runtime-api/src/internal.rs:802` builds the address of the
  called app once. The loop at `:830-855` connects to it again for up to 30 s while connections are
  refused, without asking whose it is now (backlog T-445). R-5 had the same fault and
  fixed it (`jobs/address`). `panel/review-r5-2.md` notes it for `internal.rs` and asks for a backlog
  row; I found none in `docs/backlog/`. Two more ways lead to the same fault (panel copy). Fix and test: card G-3e.
- **EVT-2 (Medium).** An open WebSocket of the **app gateway** does not keep its sandbox awake.
  `ruum-gateway/src/lib.rs:786` is the only place that asks for the upstream, which is what touches the
  instance (`apps/sandboxes.rs:956`). `proxy.rs` `splice` rechecks access only. The Kubernetes driver counts only
  touches (`kube/mod.rs:2120-2133`). Scenario: a chat page with a busy WebSocket and no other request is
  cut after the 15-minute idle time. `design-longrun.md` found the same (F-3); its card **LR-2** fixes it. No card here.

## 1. The problem

An app must tell other apps that something happened, without waiting for them and without knowing them.
An app must also learn of Ruum's own changes ("a file was added to Invoices/"). Design 9.10 asks for: at least
once, retries, a dead-letter queue, replay, and `actor` with `on_behalf_of`.

### What exists

| Part | State |
|---|---|
| `publishAppEvent` (`runtime-api/src/api.rs:827`) | Checks token, topic, size (256 KiB) and 200 properties, then answers `501`, hint `event_delivery_not_ready`. `events.rs` is empty |
| Topic rule (`core/src/apps/runtime_api.rs:717`) | A topic belongs to the `events` API whose name is its first part. The manifest has no topic list (R3-4) |
| Manifest | `events.subscribes` has `binding`, `topic`, `path`. A node22 manifest with `events` is refused (`deployments/node22.rs`, `refuse_unbuilt`); an `events` API binding answers `409 bindings_not_ready` (`bindings.rs:540`) |
| Bindings (B-3b) | Rows, scope tuples and the deployer check are built. An `events` binding only needs its `pending` mark removed |
| Journal | Written in the transaction of each change. `ruum_next_seq` locks the tenant's counter row until the commit, so `seq` has no gaps **and commits in order**. A reader with a cursor never misses a row |
| R-5 (branch) | Shared rows with leases, a claim walk that is fair between tenants, waking the app, the address asked before each connection, a credential of its own for the runtime API |
| NATS | One server on staging (2 GiB on a node's local disk, no replica) and on the laptop. **No code uses it.** No Rust client is in `Cargo.toml` |

### Limits that the design must fit

- The runtime API has no database credential and no signing key, by decision 0006-1. Network policy
  lets it reach only the core's internal listener, the sandboxes and DNS. It has **no path to NATS**.
- So the core decides, stores and signs. The runtime API only calls the app. This holds for any bus.
- Apps scale to zero. The receiver is usually asleep, and a workspace runs at most 4 sandboxes by default.
- Both processes have at least two replicas, and old and new releases run together in a rollout.

## 2. Postgres or NATS JetStream

### 2.1 The options

| | A. Postgres only | B. Postgres outbox, then JetStream | C. JetStream only |
|---|---|---|---|
| Accept and store | One transaction | Transaction, then a relay to NATS | Publish and wait for its ack |
| Lost or false events | None (as safe as every other write) | None, with one more relay to get right | A node event can be lost between commit and publish |
| Access check before delivery | In the core | In the core, so the bus gives no shortcut | The same |
| Tenant isolation | Row-level security and the existing mutation tests | Subject names and code; no row-level security | The same as B |
| Dead letters | A state of a row | Not built in: max-deliver advisories plus a store of our own | The same as B |
| Retry times, leases | Ours; R-5 has the pattern | Built in | Built in |
| Lists for people, erasure of a person | SQL | Needs an index beside the stream | The same as B |
| Backup and restore | In the database backup, consistent | A second backup; after a restore the two disagree | The same as B |
| To run | Nothing new | Three servers for safety, a client crate, a network path, credentials, alarms, upgrades | The same as B |
| Load on Postgres | All of it | Still one insert and one update per event | Little |
| Upper limit | Lowest; not measured | High | High |

The JetStream facts are from general knowledge and were not checked against its current documents.

### 2.2 Choice: A

1. **The bus does not remove the hard parts.** Rights change between publish and delivery, so the core
   must check each delivery. The app may sleep, so the core must wake it. The token must be signed by the
   core. These steps cost far more than reading a row.
2. **The bus does not remove the database.** Design 12.1 already wants an outbox for correctness. Option B
   adds a system and keeps the writes.
3. **The scale is small.** Each delivery is an HTTP call to a small sandbox, at most 4 at a time per
   tenant here. 100 tenants that each deliver 1 event a second, which is far above what step 3 expects,
   make about 400 writing transactions a second (accept, claim, start, done), about as many reads for the
   checks and the address, and at least 100 SpiceDB checks. Postgres should carry that, but **it was not
   measured**, and staging's database also serves everything else. Card R-6g measures it before the switch
   goes on for others.
4. **Failure stays simple.** One restore brings back one truth. A repeat after a restore has the same ID.
5. **It is built already, three times.** `mailing/outbox.rs`, `providers/postgres.rs` and R-5.

What A costs: event tables grow and shrink all day in the platform's own database, and a flood of events
could slow other work. The limits in section 5 and the bounded cleanup are there for this.

### 2.3 What was tried before

- `authz_outbox` applies rows of a tenant strictly in order. One row that always fails stops all later
  rows of its tenant (`authz.md` AUTHZ-1). **So a failing event must never block the next one.**
- The first version of R-5 scanned all apps at each poll and wrote logs inside the claim. The review refused
  both (`panel/retro-r5.md`). **So use a queue with a due time, and bound each round.**
- `mailing/outbox.rs` holds its transaction open while it sends. That is fine for mail, but not for calls to
  untrusted apps of up to 30 s: each would hold a database connection. **So use a lease, not an open lock.**

### 2.4 When to look again

Move the claim and wait part to a bus when one of these holds for a week: accepted-to-first-try delay
above 5 s at the 99th percentile with free runtime API places; event writes above 30 % of the platform
database's writes; or more than half of the rate that R-6g measured as the limit. The store is a trait
(`EventStore`), so the change stays inside one module. The contract below names no bus.

This changes four places of the design (9.10, the drawing in 12, the tables in 12.1 and 12.2), STEP3 (lines 1137,
1444, 1650, 2104) and principle 26 of `docs/product/direction.md`. It does not reopen a decision of section 17:
none of them names NATS. The design is the source of truth, so the owner's yes (question 1) comes before the text.

## 3. Exact behaviour

### 3.1 Declaring

```yaml
# publisher
apis:
  orders:
    visibility: internal
    protocol: events
    spec: ./api/orders.asyncapi.yaml
    scopes: [orders.read]
    topics:                                  # new
      orders.created: { scope: orders.read }
      orders.paid:    { scope: orders.read }
# subscriber
bindings:
  shop:     { node: ../../shop/shop, api: orders, scopes: [orders.read] }
  invoices: { node: /Invoices, role: view }
events:
  subscribes:
    - { binding: shop,     topic: orders.created, path: /hooks/order }
    - { binding: invoices, topic: node.created,   path: /hooks/invoice }
```

- `topics` is required for `protocol: events`, with at most 50 entries. Each name is the API name, or starts
  with it and a dot (today's rule, so two APIs never share a topic). Each names one scope of the API.
- The manifest is the truth, not the AsyncAPI file. That file is untrusted text in two very different versions
  (2 and 3) and has no place for our scopes. A topic that is missing in it gives a deploy warning.
- A subscription may end in `.*` (`orders.*`): one or more further parts. No other star. The deploy
  fails with `422` when no **requested** scope covers a topic it names, or when a pattern matches nothing. The
  check must not use the scopes of the preview: they are capped by `preview_scopes`, often to none
  (`bindings.rs` `check_api`), so each preview of a subscriber would fail.
- **A pattern gives only topics whose scope the binding has.** With `orders.*` and only `orders.read`, an event of a
  topic with the scope `orders.finance` is not matched. Publish reads the topic's scope from the live manifest each time,
  because a new release of the publisher can move a topic to another scope.
- `binding` + `topic` is unique in an app. When an exact topic and a pattern both match, both get the event.
- `visibility: external` with `protocol: events` is `422`. Events never leave the tenant.
- A `static` app has no server, so `subscribes` in it is `422`.
- **Only live apps publish and receive.** A preview checks its subscriptions and gets none.

### 3.2 Subscriptions

The rows follow the live manifest in a step of their own, `sync_event_subscriptions`, in one transaction. It runs at the
end of each `sync_live_bindings`, and again in the repair pass (`repair_bindings`), under the live switch.
It cannot be a part of `grant_bindings`: that function gets only **new** binding rows, so a release that changes only
`events.subscribes` never calls it. `live_bindings_complete` must compare the subscriptions too; else a person's
new publish does not repair them.

- `sync_live_bindings` runs **after** the release has committed, and its failure is only logged. So a subscription can start
  later than its release (until the repair pass). The deploy record shows it. "Active" means: the row exists.
- The key is app, binding name, topic pattern, **target node and API**. A release that keeps the key keeps the row, its
  waiting events and its position. A binding name that now points to another folder or app is a new
  subscription; with the old position it would get events from before its grant.
- `start` reads the path from the live manifest (as R-5 does), so waiting events use the new path at once. When the live
  manifest has no such entry, the delivery ends as `subscription_ended`.
- When the binding ends, or the release drops the entry, the row becomes `ended`. It gets no new events. Its
  waiting events stay for 7 days, so a trash and restore with a new publish goes on. Then they become dead
  letters with the reason `subscription_ended`.
- An `ended` row that becomes active again gets a new `active_since`, and a node cursor jumps to the journal position of that
  moment. What happened in between is not delivered and cannot be replayed.
- A new grant never gives events from before it. Replay has the same limit (`active_since`).

### 3.3 Publishing

`POST http://ruum.internal/v1/events/{topic}`:

1. The checks of today, then the rate, then the topic in the live manifest.
2. With a **delegated token** (refused today) the event carries `on_behalf_of`. It says who caused the
   event. It gives the receiver no right to act for that person.
3. One transaction: lock the tenant's usage row, check the rate and the storage cap, insert the event and one
   delivery for each active subscription that matches topic and scope. A refused publish writes nothing. A
   limiter in the runtime API comes first, so that a flood does not queue at the row lock.
4. `202 { "event_id": "...", "subscribers": 2 }`, only after the commit.

- No subscriber: `202` with `subscribers: 0`. Nothing is stored, because nobody could ever replay it. The key is not kept either.
- `Idempotency-Key` (1 to 128 visible characters, kept 24 hours per app): the same key and content gives the first answer
  again; the same key with other content is `409`. Without it, a publisher that retries a lost `202` makes two events.
  The key and the content are stored only as keyed hashes (HMAC with the tenant's `app-events` key): a key can hold an
  e-mail address, and a plain hash of a short content can be guessed from a dump.
- A `503` means unknown: try again with the same key.
- **Lock order**, for all code of this module: usage row, subscription, delivery. Subscriptions are locked `for no key
  update`: the insert of a delivery takes `for key share` on its subscription through the foreign key, and a plain
  `for update` in `claim` would block it, or deadlock with it.
- Ruum cannot join its transaction with one in the app's own database. The docs show the usual way: write
  the event to a table of the app, publish it from there, and use the row's ID as the key.

### 3.4 Ruum's own events

Topics in the first version: `node.created`, `node.copied`, `version.created`, `node.renamed`, `node.moved`,
`node.trashed`, `node.restored`. A binding to a file or folder covers the node and all below it.

- `node.copied` is needed: a file that is copied into the folder gives no `node.created` (`nodes/postgres.rs`, copy: only
  the nodes below the copied one get it). A file that is moved in gives only `node.moved`. The docs must say this, because
  "a file was added" is three topics.
- One change of a folder is one event for the folder, not one for each file in it (as in the journal).
- `data` has `node_id`, `kind`, `name`, `parent_id` (only inside the binding's target) and, for versions, `version_id`. It tells the state **at
  the delivery**, not at the change. The contract card fixes the fields for each topic.
- There is **no new write in the file path**. Each node subscription has a cursor (`last_seq`). It starts at the journal
  position of the transaction that made it. A bounded round reads the journal after it and makes deliveries.
- When a subscription has 1,000 waiting events, its cursor stops until there is room. The journal is the store,
  so nothing is lost and no upload is ever refused because of a slow app.
- A delivery keeps the journal `seq`, not a copy of the data. The body is made at the delivery.
- **The event ID must be the same in each try and replay**, but the journal has no ID. It is derived from tenant, `seq` and
  `at` with the tenant's key. `at` is in it because a restore of the database gives the same `seq` out again; the receiver would
  drop the new event as a repeat.
- The round first compares `last_seq` with `journal_counters`, so that a quiet tenant costs no read. It reads each tenant's
  journal **once** for all its node subscriptions, not once for each.
- The event is sent when the node is inside the binding's target and the app principal has `view` **now**. For
  `node.trashed` and for a move out of the folder, the old parent must pass this test. The body then has
  `node_id` and `gone: true`, without the new place or name. Otherwise the delivery ends as `not_visible`.
  An app has at most `edit`, so it never sees a node in the trash. The changes feed has these before-and-after rules, with their
  hard cases (`journal/feed.rs`). Take them from there as shared functions; do not write them a second time.
- `actor` is a person or agent as the pairwise ID **for the receiving app**, never a platform ID or a name.
- In step 3 an app cannot write files, so it cannot start a loop with its own folder events.

### 3.5 The request to the receiver

`POST <path>` with `Content-Type: application/json`:

```json
{ "id": "0194...", "topic": "orders.created", "binding": "shop",
  "source": "app:0190...", "at": "2026-12-22T10:00:00Z",
  "actor": "app:0190...", "on_behalf_of": "pairwise:...",
  "attempt": 1, "replay": false, "data": { } }
```

- For Ruum's own events `source` is `ruum`, and there is a `revision`: the number of the change **of this node**
  (`nodes.revision`). The journal's `seq` is not sent. It counts all changes of the workspace, so an app that may see one
  folder could measure how busy the rest is.
- Headers: `Ruum-User` (60 s, signed by the core), `Ruum-Request-Id`, `traceparent` (the publisher's trace).
- **The token has `actor: event`**, `sub: app:<publisher>` or `platform:ruum`, and a claim `event` with ID, topic
  and binding. It has no `api` and no `scopes`. With `actor: app` an event would look like a direct call from the publisher.
  A receiver that checks `sub` and scopes could then run an API action for it. The contract already says
  that an unknown actor counts as anonymous, so an old SDK gives it no more than a visitor. `roles` is empty and
  `node_roles` is `{}` (both are required claims). `exchangeAppUserToken` refuses it already (`api.rs:568`).
- The path is also reachable from outside by anyone who may use the app. The app must check the token. The SDK
  does it in one call (`events.receive`), and the docs say so first.
- Any `2xx` is success. Every other status, a redirect, a broken answer or no answer in 30 s is a
  failure. At most 64 KiB of the answer is read and thrown away.
- A `Retry-After` on `429` or `503` is respected, up to 1 hour.

### 3.6 States

```text
             claim                     2xx
 waiting ------------> leased ----------------------> delivered
   ^  ^                  |  |
   |  |  app not ready   |  | failure, attempts left
   |  +------------------+  | (next_try later, attempts + 1)
   +------------------------+
   |                        | 10th failure
   |                        v
   |   redeliver          dead ---- 14 days, or discard ----> removed
   +----------------------- +
 waiting -- 7 days old --> dead (expired | subscription_ended)
 waiting -- no right to the node any more --> dropped (not_visible)
```

`dropped` rows go with the next cleanup. They are counted, not listed: a list would tell of nodes that the app may not see.

| Situation | What happens |
|---|---|
| App sleeps | It is woken, as for a call (up to 90 s) |
| Workspace at its sandbox limit, app suspended or in the trash | Waits, asks again after 30 s or more; **no attempt is counted**. Dead after 7 days |
| App crashed or does not start | Waits, no attempt is counted, next look after 30 s, doubling to 1 h. Dead after 7 days. Each look may start the sandbox, so it must not be often |
| App answers an error, or not in time | Next tries after 10 s, 30 s, 2 min, 10 min, 30 min, 1 h, 3 h, 6 h, 12 h, each with up to 20 % added at random |
| The last 5 failures, with no success between, are of 5 **different** events | The subscription is **paused**: one trial at a time after 30 s, doubling to 1 h. A trial counts no attempt and takes the waiting event whose last try is the oldest, so one bad event cannot be each trial. One success ends the pause |
| One bad event alone | No pause: it uses its 10 attempts and becomes a dead letter after about 23 hours |
| One bad event among good ones | It waits for its next try. Later events go on |
| Runtime API stops in a delivery | The lease (at most 240 s) runs out and the event is sent again |
| A late answer after the lease was taken again | Ignored: `done` must name the current `claim_id`. The receiver may see the event twice |
| Core or database not reachable | Nothing is claimed; publish answers `503` |
| New release of the receiver in a delivery | The old sandbox may be stopped; that try fails and the next goes to the new one |
| Database failover | An accepted event has the same safety as any other Ruum write. Whether staging's two Postgres instances replicate synchronously was not found in the configuration |

**Order.** One delivery at a time per subscription, oldest due first. So events usually come in order. A failure changes
the order, and the contract does not promise it. A receiver that needs order compares `at`, or `revision` for changes of one node.

### 3.7 The delivery loop

It is the loop of R-5 with other rows. The routes are `/internal/runtime/v1/events/claim|start|address|done`, with the
credential of the scheduler.

1. `claim`: walks tenants in turn from a kept position, then subscriptions that are free and due. One transaction
   locks the subscription and the delivery (`for no key update skip locked`), and sets `claim_id` and `lease_until`.
2. `start`: outside any lock, the core checks that the receiver serves, that the binding row is active, that the
   scope tuple holds (or `view` on the node), and wakes the app. It returns the body and the token.
3. `address`: right before **each** connection (EVT-1).
4. `done`: stores the result and says whether the queue has `more` due events. Then the replica asks `claim` at once,
   not at the next poll. `done` itself claims nothing: when its answer got lost, a claimed event would hold its
   subscription until the lease ends, and a repeated `done` could not give it again. The fair walk of `claim` also needs no
   extra rule for long bursts.

Poll every 1 s. The lease covers the wake (90 s), connecting (40 s), the answer (30 s) and 60 s of margin: 220 s, set to 240 s.
A claim that was never started has a shorter lease (150 s, as in R-5). The token lives 60 s and is made by `start`, so the connect limit must stay
under that. `claim` and the cleanup read over all tenants, as in R-5 (the system setting of the row-level security); every other
statement names the tenant.

### 3.8 Dead letters and replay

New operations (tag `apps`), also in the CLI. Lists have IDs, topic, times, attempts, last status and reason,
**never the content**.

| Operation | Who |
|---|---|
| `listAppEventSubscriptions`, `listAppEventDeliveries` | `edit` on the receiving app; agents too |
| `redeliverAppEvents` (dead letters by ID, or all of a subscription, at most 1,000 a call) | `manage`, people only |
| `replayAppEvents` (one subscription, `from` and `to` in the last 7 days, at most 10,000 events) | `manage`, people only; with a dry run that gives the count |
| `discardAppEvents` (dead letters) | `manage`, people only |

- A replay makes new deliveries with the **same event ID** and `replay: true`, after the waiting events. Rights are checked again as they are then.
- Each redeliver, replay and discard is a journal entry and an audit record with counts, never content.
- The first dead letter of a subscription, and its pause, write an error record to the receiving app's logs, at most one an hour.
  The app page shows a badge.
- Each try goes to the logs of the **receiving** app (`ruum.event`, `ruum.topic`, `ruum.outcome`). The publisher's logs get one record for
  each accepted event, with the count of subscribers, but not who they are or how they did: its owner may have no right to see
  them. These records count as telemetry of their app. They do not go to the audit log. One
  audit row per event would flood it and would record what each person does. **Provisional.**

## 4. Tables

One migration, new tables only. `0046` is the last on main; R-5 and RT-SEC both use `0047`, so the integrator gives
the number. Each table has `tenant_id` first in its key, and forced row-level security.

| Table | Main columns |
|---|---|
| `app_event_subscriptions` | app, binding, topic pattern, source (`app` or `node`), target node, api, state, `active_since`, `last_seq`, the events of the last failures (at most 5), `paused_until`, `created_at`, `ended_at` |
| `app_events` | id (UUIDv7), source app, topic, scope, `on_behalf_of`, trace, sealed content, bytes, keyed hashes of the idempotency key and of the content, `published_at` |
| `app_event_deliveries` | id, subscription, event **or** journal `seq`, state, attempts, `next_try`, `claim_id`, `lease_until`, last status, reason, `replay`, `finished_at` |
| `app_event_usage` | stored bytes, waiting count, publish window and its count. One row per tenant, locked by publish and cleanup, so that the caps are exact across replicas |

- `app_events` has no cascade from the publishing app. A purge of an app deletes its rows in bounded batches first, as
  `delete_app_bindings` does; one cascade over 100,000 deliveries would hold the purge transaction for long.
- `tenant_keys_purpose_check` lists the purposes, so the migration must widen it (as 0031 did).
- Partial indexes: due rows (`state = 'waiting'`) by tenant, subscription and `next_try`; leased rows by `lease_until`;
  finished rows by `finished_at`.
- The content is sealed with a tenant key of a new purpose `app-events` (as `telemetry-raw` in migration 0031). A database
  dump or a backup then has no readable content without the key.
- Cleanup: 1,000 rows a batch, fair between tenants. An event goes when it is 7 days old and has no waiting or dead delivery.
- When an account is deleted or a member removed, the erasure pass clears `on_behalf_of` on stored events (the trigger
  pattern of 0031). Personal data inside `data` belongs to the app and goes with the times above.
- Node events use the rows of the journal, which has no retention today. If a journal retention comes, it must stay behind
  the oldest `last_seq` of the last 7 days, and a cursor that fell behind must be reported, not skipped.

## 5. Limits (all provisional, none measured)

| Limit | Value | Over it |
|---|---|---|
| Event size | 256 KiB (contract) | `413` |
| Subscriptions per app | 20 (schema) | `422` at deploy |
| Subscriptions that match one topic | 20 | `409` at the deploy of the 21st. The rows come after the release, so two deploys at the same time can pass it by a few; that does no harm |
| Publish rate | 600 a minute per app, 1,200 per tenant | `429` with `Retry-After` |
| Waiting per subscription | 10,000 app events | The new delivery starts as a dead letter `backlog_full` (without content of its own); the publisher and other receivers go on |
| Waiting per node subscription | 1,000 | The cursor waits |
| Stored bytes per tenant: the content, **plus 512 bytes for each event and for each delivery** | Free 16 MiB, Personal 64 MiB, Team 256 MiB | First the content of the oldest delivered events goes (it is only for replay); the row with the idempotency hash stays its 24 hours. Then publish is `429`, hint `event_storage_full`. **Waiting events and dead letters are never dropped for room.** A warning at 80 % |
| Stored content in all | alarm at 1 GiB, stop at 2 GiB | Only tenants above 1/16 of the total get `429` |
| Deliveries at a time | 1 per subscription, 4 per tenant, 128 per replica | Wait |
| Answer time | 30 s | Failure |
| Attempts and age | 10 attempts, 7 days | Dead letter |
| Kept for replay / dead letters | 7 days / 14 days | Removed; the page shows the date |

Why rows count: 600 events a minute with 20 subscribers make 17 million delivery rows a day. With small events a limit
on content alone would never stop that.

One known coupling: a receiver that stays broken fills its tenant's storage in the end, and then publishers of that tenant get
`429`. It never touches another tenant. The alternative is to drop events in silence, which breaks the owner's rule.

**Cost.** Meters: events accepted, deliveries tried and bytes stored, per app and day. They replace the NATS line of STEP3
"Costs and metering". Events also wake sandboxes, and one event an hour keeps an app up for a quarter of each hour. The
sandbox meters show this, charged to the receiver. The docs must say so. Events also take places of the workspace's
sandbox limit (4): see "open" in section 13.

## 6. Direct calls: the rest of T-255

### 6.1 Address before each connection (G-3e) and retries (G-3h)

- Only `GET`, `HEAD` and `OPTIONS`. Only when the connection failed or broke **before the head of an answer**. One more
  try after 100 to 300 ms, inside the same 30 s.
- An answer of the called app, also `502` or `503`, is never retried. The caller decides. This also stops
  growth in chains: with a retry of answers, 3 hops could make 8 calls out of one.
- **G-3e, the security fix.** Right before each connection, the first one too and for any method, the runtime API asks the core
  for the address (`call/address`) and gets a new token when the old one has less than 30 s left. The question needs
  the call's ticket, does not use the ticket up and counts nothing. As in R-5: a connect limit of 900 ms for one
  try and no kept connections (`pool_max_idle_per_host(0)`). A new connection for each call costs a little; measure it.
- In a rollout an older core has no such route. Then the first connection uses the address of the answer, as today, and there is
  **no** second one: the call ends with `502`. Put the core out first.
- The wait for an app that starts (INT-COLD) stays: a **refused** connection sent nothing, so any method connects again within the
  deadline, now with a new question each time. The one more try above is for a connection that broke after the request was sent.
- No budget for retries: there is at most one, only after a failed connection, and the answer to the caller is a `502` that the
  next hop does not retry. So retries do not grow along a chain, and the breaker stops the rest.
- One audit record and one telemetry row per call, with `ruum.tries`.

### 6.2 Circuit breaking (G-3h)

- State per replica, in memory, for (tenant, calling principal, binding, API). The caller is part of the key on
  purpose: one app cannot cut off the others from a shared app.
- Counted as failures: no connection, a broken connection, the deadline. Not counted: any status that the app sent, a
  waking app, and refusals by Ruum's own limits.
- It opens at 10 or more calls in 30 s with at least half failed. For 10 s each call gets `503 unavailable`, hint
  `called_app_failing`, with `Retry-After`, without a question to the core. Then one trial call goes through. A failure
  doubles the time, up to 60 s.
- It gives nothing away: the caller learns only about its own calls. A refused call sent nothing, so it has no
  audit record.
- At most 65,536 keys. When full, a new key has no breaker (calls go through; the other limits hold).
- Gain: today each call to a crashed listener holds a place for up to 30 s (P-229).

### 6.3 Streamed answers (G-3f)

Today the whole answer is read (at most 10 MiB) within 30 s. So server-sent events and AI answers do not work between apps.

- New manifest field in an `http` API: `transports`, default `[http]`, also `stream` and `websocket`. The called app
  opts in, because an open stream costs it memory.
- The answer is streamed when the API allows it **and** the answer is `text/event-stream` or has no `Content-Length`.
  Everything else stays as it is. The request body is still read whole.
- **No record, no answer** still holds: `call-done` with the status goes to the core when the head arrives, before the first
  byte goes to the caller. The 120 s ticket is enough. Bytes and duration come in a second record at the end.
- Every 5 s the replica asks the core (`stream/check`) with a stream ticket: caller and called app still serve, binding and scopes
  hold, the delegated person still has `use`. When data went by since the last question, it also **touches both sandboxes**, so
  neither goes to sleep. A silent stream keeps nothing awake (the rule of `design-longrun.md`, LR-2; use its code).
  A refusal, or no answer for 15 s, closes the stream.
- The stream ticket has a type of its own, signed by the core, bound to the caller's instance, valid for 60 minutes. The caller's own token can end earlier.
- At most 16 KiB are held in each direction, so a slow reader slows the sender. The byte rates of `limits.rs` apply.
- A stream leaves the request count (32 per app) and takes a stream place: 8 per calling app, 32 per tenant, 256 per
  replica. It ends after 5 minutes without a byte or after 60 minutes.
- An error after the head cannot become a status. The connection is cut, so the caller sees a broken answer, not a short good one.
- In a rollout streams end within the 30 s of grace. Clients must connect again; the docs say so.

### 6.4 WebSockets (G-3g, only when needed)

The same as 6.3, plus: `Upgrade` passes only for `websocket` and an API that allows it. The server side of the listener needs
upgrades turned on (`lib.rs` `serve`). The joining code of the app gateway (`proxy.rs`: `splice`, `FrameTracker`, close frames)
moves to a shared crate, so that there is one copy. No `Origin` rule: the caller is an app, not a browser. Close codes: `1008` for lost access,
`1001` for idle, `1012` for a rollout.

### 6.5 Not here

Calls and events between tenants. Design 9.10 allows only external APIs there. Triggers with `run:` and signed webhooks from
outside (design 9.11) can use the same delivery rows later.

## 7. Threat model

Attackers: code of a publisher, code of a receiver, a person who may use the receiver, another tenant, a stolen workload token.

| Attack | Answer | Test |
|---|---|---|
| Read or cause events of another tenant | Row-level security, `tenant_id` in every query, subscriptions resolve only in the caller's tenant | Isolation suite; one mutation per query that drops the filter |
| Publish as another app, or on its topic | Source comes only from the token and the sandbox's network identity (RT-GATE); topic from the live manifest | A foreign topic is `403`; `source` in the body is ignored |
| Subscribe without a right | The deployer check of B-3b on the scope; a scope per topic | A deploy without `grant` on the scope fails |
| Go on receiving after a revocation | Row and tuple are checked at each `start` | Revoke between claim and start: no request |
| Learn about files outside the folder | `view` now; no new place on a move out; no `seq` | Move out, restricted item, trash |
| Get events from before a grant by a new target under an old binding name | The target is part of the subscription's key | Point the binding to another folder: nothing from before arrives |
| Get topics of a scope that was not granted, through `.*` | Publish and `start` compare the topic's scope with the binding | A new topic with another scope under a granted pattern |
| Pass an event off as an API call, or fake an event from outside | `actor: event` without `api` and `scopes`; the gateway strips `Ruum-*` | An API route of the SDK refuses an event token; a visitor's POST to the path is refused by `events.receive` |
| Act for a person because an event names them | `on_behalf_of` is information; no route accepts an event token as a user token | `exchangeAppUserToken` refuses `actor: event` |
| Send the event to another tenant's reused address | Address asked right before each connection | The instance changes between two tries |
| Make Ruum call an internal address | The host comes only from the driver; the path from the checked manifest; no redirects, no proxy | Paths `//host/x`; a `302` answer is a failure and is not followed |
| Flood: events, slow answers, endless answers | Rates, places per tenant, 30 s, 64 KiB | A tenant with 1,000 slow events does not delay another tenant's event |
| Loop between two apps | Rates and the sandbox limits bound it. The SDK passes on a depth and stops at 10; hostile code can leave it out | Two test apps in a loop stay under the rate |
| Replay old secrets after a new grant | Nothing from before the subscription; people with `manage` only | Replay with `from` before the grant gives none of it |
| Read contents in the database, a backup, logs or lists | Sealed content; no content in logs, lists, errors or the audit log | A marker in the content is found nowhere in clear text |
| Take deliveries by reaching the core's listener | The scheduler's own credential; without it the routes refuse | As `jobs-routes-without-credential` |

What stays: the short time between the address answer and the connection, as for every gateway request (closing it needs an
authenticated connection to the sandbox). A receiver can store and pass on what it gets. That is what the grant allows.

## 8. Contract changes (one contract card)

1. `manifests/app.schema.json`: `apis.*.topics` (required for `events`), `apis.*.transports`, a narrower `subscribes.topic`
   (`.*` only at the end; `node22` refuses `events` today, so check `static` manifests), and no "NATS JetStream" in the text.
2. `apps/runtime.openapi.yaml`, `publishAppEvent`: the delegated token, `Idempotency-Key`, the `202` body, `400`, `401`, `409`, `429`, `503`.
3. New `apps/event.schema.json`: the body of 3.5, with examples. Receivers ignore fields they do not know.
4. `apps/user-token.schema.json`: the known actor `event`, the prefix `platform:`, the claim `event`.
5. `openapi.yaml`: the five operations of 3.8, marked `planned` until R-6d1; `AppUsage` gets the event meters.
6. `events/`: `app.events_redelivered`, `app.events_replayed`, `app.events_discarded`, written first in a release after one that can read them (design 12.7).
7. `apps/README.md`: at least once, repeats, the token check, retries of `GET`, `called_app_failing`, streams.
8. Not contracts, card R-6a2: DESIGN 9.10, 12, 12.1, 12.2; `docs/product/direction.md` principle 26; STEP3 "Apps calling apps", card R-6 and the metering row; `docs/ops/policy.yaml` (`queue.redeliver`, `queue.purge`, the `jetstream` path) and
   `runbooks/queue.redeliver.md` ("a dead-letter subject of NATS JetStream" becomes "dead event deliveries").

## 9. Rollout

1. First release: tables, routes and code, with `RUUM_APP_EVENTS` off. Manifests with events stay refused, as today.
2. Next release: on. Turn it on in the core and the runtime API together. A core of the first release that takes part in the rollout
   knows the tables, so no delivery is lost.
3. Off again: publish answers `503` (built: `501`, see section 17), nothing is claimed, stored events wait.
4. New alarms: age of the oldest due delivery, stored bytes, leases that ran out, paused subscriptions.

## 10. Cards

Before all of them: `s3/r-5` is on main. Every card with a security rule gets a mutation whose pattern matches once, and a Kimi review.

```markdown
ID:          R-6a1
Goal:        The contract changes 1 to 7 of section 8.
May change:  contracts/, gallery/reference/ (generated).
Done when:   the schemas and their examples validate; a manifest with events without topics, with a
             star in the middle, or with a scope that the API lacks is refused; each node topic has
             its fields.
After:       the owner's answer to question 1
```

```markdown
ID:          R-6a2
Goal:        The texts of point 8 of section 8.
May change:  docs/DESIGN.md, docs/STEP3.md, docs/product/direction.md, docs/ops/.
Done when:   git grep finds NATS only as history or as the choice of section 2.4.
After:       the owner's answer to question 1
```

```markdown
ID:          R-6b1
Goal:        The event store: tables, EventStore (memory and Postgres, one conformance suite), caps,
             sealing, cleanup, erasure, purge of an app.
May change:  migrations/ (one file), crates/ruum-core/src/apps/events/ (new), privacy/keys.rs (a purpose),
             apps/store/ (the purge).
Done when:   each cap holds with 16 publishers on two stores, also with empty events and 20
             subscribers; publish, claim, done and purge in parallel never deadlock; cleanup removes no
             waiting event; a deleted person is no longer in on_behalf_of; a marker in the content or
             in the key is not in a table dump; the isolation suite covers each table.
After:       R-6a1, R-5
```

```markdown
ID:          R-6b2
Goal:        Subscriptions follow the live manifest (3.1, 3.2), with the repair.
May change:  crates/ruum-core/src/apps/events/, apps/bindings.rs, apps/deployments.rs,
             apps/deployments/node22.rs (the refusal behind the setting), apps/manifest.rs.
Done when:   a release that changes only events.subscribes changes the rows; a sync that fails after the
             release is repaired by the next round and by a new publish; the same binding name with
             another target is a new subscription; trash, restore and publish keep waiting events and give
             nothing from between; a preview with capped scopes passes; a deploy without the scope fails.
After:       R-6b1
```

```markdown
ID:          R-6b3
Goal:        publishAppEvent.
May change:  crates/ruum-core/src/apps/events/, apps/runtime_api.rs, crates/ruum-api/src/internal.rs,
             crates/ruum-runtime-api/src/api.rs.
Done when:   a 202 always has its rows, also when the process is killed after the answer; two
             publishes with one key give one event; no subscriber stores nothing; a pattern gives no topic of
             another scope; a marker in the content is in no log and no error.
After:       R-6b2
```

```markdown
ID:          R-6c
Goal:        Delivery of app events: claim, start, address, done; retries, pause, leases; the
             event token; log records of both apps.
May change:  crates/ruum-runtime-api/src/events.rs, main.rs; crates/ruum-core/src/apps/events/;
             crates/ruum-api/src/internal.rs; scheduler.rs only to share its loop.
Done when:   a receiver gets each event at least once with two replicas, one of them killed in the
             middle; a sleeping app is woken; the 10th failure is a dead letter, also when the bad event is
             the only one; a bad event does not hold the next; 5 different failures pause, the pause burns
             no attempts and ends also when the oldest event is bad; an app that crashes at the start is
             looked at no more than once an hour in the end; a lost answer of done holds nothing; a binding
             revoked between claim and start gives no request; an instance that changes between two
             tries gets nothing meant for the old one; a tenant with 1,000 slow events does not
             delay another tenant by more than two polls (with free places).
After:       R-6b3
```

```markdown
ID:          R-6d1
Goal:        Dead letters and replay: the operations of 3.8 and the CLI.
May change:  crates/ruum-core/src/apps/events/, crates/ruum-api/src/routes/apps/, crates/ruum-cli/,
             contracts/openapi.yaml (planned marks).
Done when:   redeliver and replay keep the event ID; replay never goes before active_since; an agent
             gets user_required; lists have no content; the permission suite covers all five; an event
             from before the present binding stays undelivered after redeliver and replay (section 18);
             contracts/apps/README.md says how long an app keeps the event IDs (now: 30 days).
After:       R-6c
```

```markdown
ID:          R-6d2
Goal:        Meters and alarms of events (sections 5 and 9).
May change:  crates/ruum-core/src/apps/events/, deploy/ (alarms).
Done when:   the meters of a test run equal its events, tries and bytes; each alarm fires in a test;
             redeliveries, replays and dry runs have a budget of their own: after a replay of 10,000
             events a publish in the same minute is accepted (sections 18 and 19).
After:       R-6c, R-6d1, I-8
```

```markdown
ID:          R-6e
Goal:        Ruum's own node events for a binding's folder.
May change:  crates/ruum-core/src/apps/events/ (the journal reader), journal/feed.rs (only to share its rules).
Done when:   50,000 new files in a bound folder all arrive and no upload waits; changes from
             parallel transactions are never skipped; nothing outside the folder, nothing the app
             cannot view, and no new place of a node that moved out is sent; the actor is the
             pairwise ID for that app; two subscriptions do not slow each other; a copied file and a moved
             file arrive; a replay has the same ID; the same seq after a restore has another ID.
After:       R-6c
```

```markdown
ID:          R-6f1
Goal:        SDK (events.publish, events.receive), docs for app authors and a gallery example.
May change:  sdk/node/, gallery/, docs/.
Done when:   events.receive refuses a missing, foreign or old token and an API call token; the
             example drops a repeated ID through a table.
After:       R-6c
```

```markdown
ID:          R-6f2
Goal:        The events part of the app page, in English and Estonian.
May change:  web/src/ (app page), docs/ux/apps/.
Done when:   the page shows paused and dead deliveries, with redeliver and replay behind a
             confirmation that shows the count.
After:       R-6d1
```

```markdown
ID:          R-6g
Goal:        Measure: accepted and delivered events a second, delay, load on Postgres, table growth.
May change:  bench/ (new folder), docs/.
Done when:   a run on the build server gives the highest steady rate, the delay at half of it, and
             the effect on a normal API request; the person chooses the limits of section 5 from it.
After:       R-6c
```

```markdown
ID:          G-3e
Goal:        The internal gateway asks for the address before each connection (EVT-1).
May change:  crates/ruum-runtime-api/src/internal.rs, core_api.rs;
             crates/ruum-core/src/apps/runtime_api.rs; crates/ruum-api/src/internal.rs.
Done when:   an address that goes to another app gets no byte: between two tries, while a slow request
             body arrives, and after an idle connection was closed; a ticket gives an address only for its own
             call; an old core without the route gives 502 and no second connection; a cold
             start works as before. A mutation that uses the first address again fails.
After:       nothing. Do it first: it closes a security gap and needs no decision.
```

```markdown
ID:          G-3h
Goal:        One retry of safe methods, and the circuit breaker.
May change:  crates/ruum-runtime-api/src/internal.rs, breaker.rs (new).
Done when:   a POST is never sent twice; a GET whose connection breaks before the head succeeds at the
             second try with one audit record; an app's 503 is not retried; a dead app gives a quick
             503 after 10 calls and recovers; caller A's failures never open caller B's breaker.
After:       G-3e
```

```markdown
ID:          G-3f
Goal:        Streamed answers between apps.
May change:  crates/ruum-runtime-api/src/internal.rs, stream.rs (new), limits.rs; the core's call
             answer and stream check; the manifest check.
Done when:   the first byte arrives while the app still writes; a 20-minute stream with data keeps both
             sandboxes awake, a silent one does not; a revoked binding ends it within 10 s; a slow reader holds at most the
             buffer; a failed record gives 503 and no byte; an API without `stream` works as before.
After:       R-6a1, G-3e, LR-2 (design-longrun.md)
```

```markdown
ID:          G-3g
Goal:        WebSockets between apps, with the joining code shared with the app gateway.
May change:  a new crate for the shared code, crates/ruum-gateway/src/proxy.rs,
             crates/ruum-runtime-api/src/{lib,internal,stream}.rs.
Done when:   the gateway's WebSocket cases pass unchanged on the shared code; a revoked binding closes
             with 1008; an upgrade to an API without `websocket` is refused before the app sees it.
After:       G-3f, and the first app that needs it (question 3)
```

```markdown
ID:          O-NATS
Goal:        Take the unused NATS out of staging and the laptop stack.
May change:  deploy/staging (values, helmfile, network policy, secrets, probes, tests), deploy/dev,
             scripts/dev.sh, docs, the sandbox tests that name NATS as a forbidden address.
Done when:   up.sh plans no NATS; the network probe and the sandbox suite pass with another
             forbidden address in its place; its password is gone from the secret lists.
After:       the owner's answer to question 1; removing the volume on staging needs the person
```

Order: G-3e now, then G-3h. R-6a1 and R-6a2; R-6b1, R-6b2, R-6b3, R-6c in a row (the same files); then R-6d1, R-6d2, R-6e, R-6f1 and R-6g side by side;
R-6f2. The switch goes on for others only after R-6b1 to R-6d2 and R-6g. G-3f after LR-2; G-3g when needed.

## 11. Questions for the owner

1. **May events run in Ruum's own database, and may we remove NATS, the separate message system that nothing uses yet?**
   Recommended: yes. It is one system less to run, back up and secure. We measure, and we can add NATS later without a change for apps.
2. **How long may Ruum keep the content of events?** Recommended: 7 days, so that an app that was broken over a weekend can catch up,
   and 14 days for events that failed for good. Content is stored encrypted and is not shown on screen.
3. **Do apps need live two-way connections (WebSockets) to each other now?** Recommended: not yet. Streamed answers, which AI apps
   need, come first. WebSockets between a visitor and an app work already.
4. **Who may send failed or old events to an app again?** Recommended: only people who manage the app, not agents, because it can
   repeat real actions such as an e-mail or an order. Agents may see that events failed.

## 12. What was not read or checked

- Nothing was measured or run. The Postgres load, table growth and delays are estimates.
- JetStream facts were not checked online. The replication mode of staging's Postgres was searched for, not found.
- Of `s3/r-5`: the module, the scheduler, the migrations and the reviews were read; its store SQL only by outline, its tests not.
- Not read: how O-3a makes issues out of errors, the SDK code, the web UI, the CLI, `s3/i-8` (meters), `s3/rt-sec` and `s3/gw-2`.
  R-6d1, R-6d2, R-6f1 and R-6f2 must look at them first.
- DESIGN and STEP3 were read in the parts on apps, apps calling apps, architecture, metering and decisions, not as a whole.
  STATUS was read in part, mostly by search.

## 13. Critic

A second reading of this design on 2026-12-22, against `3ab39b5a` and `cb05a1dc`, by reading only. The choice of Postgres, at least
once, and "the core decides, the runtime API calls" hold. The text above is already corrected.

### Changed

| # | Severity | What was wrong | Now |
|---|---|---|---|
| 1 | High | Subscriptions were written by `grant_bindings`. That gets only new binding rows, so a release that changes only `events.subscribes` would change nothing. It also runs after the release commit, and a failure is only logged (`deployments.rs:1615-1628`) | A sync of its own, with the repair (3.2) |
| 2 | High | The key had no target. A binding name that points to another folder kept its old cursor and gave events from before the grant | Target and API are in the key; `active_since` |
| 3 | High | 5 failures "over any events" paused, and trials counted no attempt. One bad event alone would never become a dead letter. It would be tried each 15 minutes for 7 days and keep the sandbox awake all that time | 5 different events; trials change the event; up to 1 h apart (3.6) |
| 4 | High | A pattern such as `orders.*` could deliver topics of a scope that was not granted | Publish and `start` compare the scope (3.1) |
| 5 | High | The storage limit counted content only. Small events could make 17 million rows a day for one app | 512 bytes for each row (5) |
| 6 | High | EVT-1 was larger than described: a slow request body and kept connections have the same fault | Wider fix in G-3e, now a card of its own (6.1) |
| 7 | Medium | Publish and `claim` could block or deadlock each other through the foreign key and the usage row | A lock order, `for no key update` (3.3) |
| 8 | Medium | A lost answer of `done` held the next event of the subscription for 240 s | `done` says `more`; only `claim` claims (3.7) |
| 9 | Medium | Node events had no stable ID, no defined fields, and missed copied files | 3.4 |
| 10 | Medium | The journal's `seq` told a receiver how busy the whole workspace is | `revision` of the node (3.5) |
| 11 | Medium | The deploy check used granted scopes, which are capped in a preview, so previews would fail | Requested scopes (3.1) |
| 12 | Medium | No rule for an app that crashes at the start | 3.6 |
| 13 | Medium | The publisher's logs named the receivers and their failures | 3.8 |
| 14 | Low | The idempotency key and a plain content hash could be read or guessed in a dump | Keyed hashes (3.3) |
| 15 | Low | The load estimate left out `start`, the reads and SpiceDB; the list of texts that name NATS was not complete | 2.2, 2.4, 8 |

**Taken out as not needed:** the retry budget of 10 % (one retry, only after a failed connection, cannot grow), the chain of 20 events in
`done`, and card G-1c (the same work as LR-2 in `design-longrun.md`).

**Cards split:** R-6a in 2, R-6b in 3, R-6d in 2, R-6f in 2, and G-3e in the security fix and G-3h. Cleanup and erasure moved
from R-6d to R-6b1: no content may be stored before it can be deleted.

### Open

1. **Events and visitors share the 4 sandbox places of a workspace.** Four receivers that wake for events hold all places for 15 minutes or more,
   and a visitor of a fifth app gets `over_limit`. Jobs (R-5) have the same effect. Proposal: an event may not take the last free place when
   the limit is above 1. It needs a parameter in `sandboxes.rs` and in the store's admission. Decide before the switch goes on for others.
2. **Audit.** Design 9.10 says that every hop of a delegation chain is in the audit log. An event with `on_behalf_of` is written only to the app logs
   here. Either the design text says that events are different, or `publish` with a delegated token writes one audit row. R-6a2 must
   settle it. I recommend the one row at publish.
3. **A broken receiver can stop the publishers of its own tenant** (section 5) for up to 14 days, until a person discards the dead letters. The
   warning at 80 % must reach a person, not only a log. A share for each receiving app would limit it; not designed.
4. **Time between a release and its subscriptions.** App events published in it are lost for a new subscription. To close it, the rows must be
   written in the release transaction. That is a larger change of `switch_live`, and not needed for the first version.
5. **`start` and the revocation.** After `start` has answered, a revoked binding still gets this one event (at most about 70 s later). `address` should
   check the binding row again; it is one indexed read. R-6c decides after a measurement.
6. **Restore of the database.** Events accepted after the backup are lost, though the publisher got `202`. The docs for app authors must say it.
7. **The size of R-6c.** It is still large (loop, states, token, logs). Its parts cannot be tested alone, so I left it whole. The builder may give the
   states with the store first.

### Not checked

Nothing was run. That the HTTP client connects again by itself after a closed idle connection is general knowledge about it, not read in its source;
the test in G-3e shows it. Not read: the store SQL and the tests of R-5 (only their outline), `s3/gw-2`, `s3/rt-sec`, `s3/i-8`, the SDK, the web UI,
the CLI, STATUS, STEP2, `t5-sandbox.md`, `t5-privacy.md`, and the parts of DESIGN and STEP3 outside this subject. The backlog was only
searched for words, not read row by row. The numbers in section 5 are still guesses. Sections 6.3 and
6.4 were compared with `design-longrun.md` in part, not line by line.

## 14. As built: R-6a1 and R-6a2 (card EVT-A)

| Subject | This page | Built |
|---|---|---|
| The refusal of a topic with an unknown scope | R-6a1 changes only `contracts/` | JSON Schema cannot compare two parts of a manifest. So `apps/manifest.rs` checks that a topic belongs to its API and that its scope is one of the API's |
| A manifest with events before the switch | refused | A node22 app: refused, as before. A static app could declare an `events` API (it can never publish). Now a new deploy needs `topics`, and `topics` are `409 runtime_not_ready` until the switch `events_enabled`, which no server sets yet |
| Old versions without `topics` | not named | They stay live, and a preview from before can still be published. A new deploy needs `topics`, so it waits for the switch. So R-6b3 must take a missing list as "no topics" |
| Names that look like Ruum's own topics | not named | An `events` API may be named `node` or `version`. The README tells receivers to look at `sub`. R-6b2 decides whether to reserve the two names, before the switch |
| Approvals of agents' publishes | not named | `changes` does not show topics and subscriptions. An agent's publish that adds or changes them is `409`, hint `events_need_a_person`. The card that shows them removes this |
| Old servers during a rollout | not named | `BOUND_VERSION` and `REVIEW_RULES` are 4, so a server of the release before does not use an approval of the new one. Approvals from before are stale: the agent asks again. That does not stop an old server that asks, decides and publishes all by itself: it releases a stored preview without a new check of the manifest. So no preview with `topics` may exist while such a server runs. **The card that makes the switch a setting (R-6b) must not turn it on in the release of EVT-A**, only in a later one; a server of EVT-A with the switch off refuses to publish such a preview |
| Cases of the test kit for the five operations | R-6d1 | They exist, planned, with a subscription ID that does not exist. **R-6d1 must** seed subscriptions and deliveries in both workspaces and add the mixed cases: the app of one with the subscription of the other, and `delivery_ids` of another subscription |
| Waiting deliveries of node events | not named | `view` is checked only at `start`. **R-6d1 and R-6e must** not show a waiting delivery of `source: node` (nor count it) before the check, or the contract must say what the lists leave out |
| `delivery_ids` that do not fit | not named | **R-6d1 must** fix one answer for an ID that is unknown, not dead, or of another subscription, the same for all three |
| `transports` | R-6a1 adds the field, G-3f builds it | A value other than `http` is `409 runtime_not_ready` until G-3f, which must also show `transports` to the approver (`apis_changed`) and raise `BOUND_VERSION` |
| Audit (section 13, open 2) | R-6a2 settles it | One audit entry for an event that is published with a delegated token, none for other events and for deliveries (DESIGN 9.10). Provisional |
| `redeliverAppEvents`, `replayAppEvents` on an `ended` subscription | not named | `409 conflict` in the contract. Provisional |
| NATS in the texts | R-6a2 takes it out | The run of card OPS-10 had done most. SMALL-50 took it out of two comments in `deploy/staging/talos/patches/` |

## 15. As built: R-6b1 (the store; card EVTB1)

Code: `crates/ruum-core/src/apps/events/` (its module docs hold the order of locks), migration `0102_app_events.sql`. Nothing publishes or
delivers yet. The server calls only the clean-up, the erasure of people and the purge of an app.

| Subject | This page | Built |
|---|---|---|
| Tables | four | Seven. `app_event_rates` holds the publish window of one app, so an app's window needs no lock of its own. `app_event_erasure_jobs` and `app_event_erased_people` are for the erasure |
| Erasure of a person | `on_behalf_of` is removed | Triggers on `memberships` and `users` leave a job (as migration 0031 does for telemetry), and a pass clears the ID in batches. A pass starts every 5 s, or when a longer one ends; the clean-up does not hold it up. An account's pass visits every tenant, 256 in one pass: look at it again when there are many tenants. For one hour after it, a late event of the person is stored without the ID. So a person who left and joined again within the hour is missing in new events. A server without Postgres has no triggers: R-6b3 must call `erase_person` there if it needs it |
| Scopes of a subscription | not named | The row holds the scopes that the binding has, because the publish must compare them in its own transaction. **R-6b2 must** fill them, and write them again when the binding changes |
| The rate | 600 and 1,200 a minute | Fixed windows of a minute: two windows that touch allow twice as many in a short time |
| Room for new events | the oldest delivered events go | An event with a key that is younger than 24 h keeps its row (512 bytes) without content. So many events with keys can fill the storage with rows for up to 24 h |
| Room, when the cap falls or old events free little | not named | One publish removes about 1,000 rows of settled events. When that is not enough to end below the cap (a smaller plan, the platform above 2 GiB), the event is still accepted if it takes no more than the call freed: above its cap a tenant never stores more than before, and comes down to the cap as far as settled events allow. When it frees less than the event takes and other settled events are left, the answer is `MakingRoom`: the event is not stored, but the removed rows stay removed, and the same publish tried again at once goes on. **R-6b3 must** try again a few times itself, then answer `503` with a short `Retry-After` (the contract has it), never `event_storage_full`. `StorageFull` comes only when all settled events together free too little for the event, and it writes nothing. A tenant above its cap that publishes nothing keeps its events until the clean-up after 7 days |
| Refused publishes | write nothing | They count in no rate (`StorageFull`, `KeyReused`, `MakingRoom`). The limiter of the runtime API (3.3, step 3) **must** count them: R-6b3 |
| Scope at `start` | checked again (section 7) | `start` checks only that the subscription is active. **R-6b2 and R-6c must** compare the event's scope (`StoredEvent.scope`) with the scopes that the binding has now, before the app is called |
| The end of a tenant | not named | No code deletes a row of `tenants` today. A card that adds it must clear the tables of events first: their foreign keys do not cascade |
| Backlog of 10,000 | the event starts as a dead letter | It does, and as every dead letter it holds its event. The storage cap covers it |
| The cap of the platform (2 GiB) | a cap | The sum over all tenants is read at most every 10 s, so it is not exact. The cap of a tenant is exact |
| A lease that runs out | the delivery goes back | When it was started, it counts as a failure (`lease_ran_out`), so an event that always stops its server becomes a dead letter |
| Journal retention and `last_seq` | R-6e | Not built. A subscription to a node has its place in the journal already |
| The warning at 80 % | a warning | Not built: R-6b3 or R-6c, together with the publish |

Measured on 2026-12-29 on the build server (shared with other builds, a test build without optimization, Postgres 17 in a container) with 1,000,000 deliveries
and 50,000 events of 1 KiB in 10 tenants, half of them waiting (`postgres_measure_with_a_million_rows`, run by hand):

| Call | p50 | p99 |
|---|---|---|
| publish to 20 subscribers, 1 publisher | 11 ms | 16 ms |
| the same, 10 publishers of 10 tenants (340 a second) | 28 ms | 57 ms |
| publish that must make room | 16 ms | 25 ms |
| a round of claims with 40 deliveries | 148 ms | 218 ms |
| start | 3 ms | 6 ms |
| done | 5 ms | 9 ms |
| a clean-up step of 1,000 rows | 90 ms | 200 ms |

The purge of an app with 100,000 deliveries took 6.5 s in 110 steps.

## 16. As built: R-6b2 (the subscriptions; card EVTB2)

Code: `crates/ruum-core/src/apps/events/subscriptions.rs` (its module docs say who writes the rows), with three new calls of the store. No migration.
Nothing publishes or delivers yet, and no server turns the switch on. With the switch off a deploy with events is refused as before.

| Subject | This page | Built |
|---|---|---|
| When the rows are written | at the end of each `sync_live_bindings`, and in the repair | Also in the repair of a release that was cut off, and when a person publishes the live version again. So a rollback, also the automatic one, takes the subscriptions of its version back. A failed sync keeps the record of the release, and the sweeper tries again |
| The transaction | one | Each write of the rows is one transaction. The manifest and the bindings are read before it. So the sync reads them again after each write, until what it reads is what is there |
| The automatic rollback and bindings to an API | not named | It is refused for a version with a binding to an app that the app itself cannot see: the check of the automatic rollback reads the target as the app. This was so before for `http` APIs. So such a subscriber goes back only by a person. A row of its own is needed for this |
| When a binding ends | the row becomes `ended` | The subscription ends **before** the binding goes, and the look is repeated after it (a sync may have written it again). This step only takes away: it ends rows and removes scopes, and never adds. A failure before the end stops the end; a failure after it is logged, and the round of upkeep repairs it |
| A release that narrows a binding | not named | The old binding ends before the release commits, and the new one starts after it. So the subscription ends and comes back with a new `active_since`: an event of these seconds is not delivered |
| The repair | under the live switch | The comparison runs without the switch; only a difference takes it. A round looks at the apps with a binding on the targets of that round, and at 200 apps of each tenant that have a subscription |
| Scope at the claim and at `start` | checked again (section 7) | Both compare the scope of the event with the scopes in the row, which follow the binding. A claim ends a delivery whose scope the binding lost as a dead letter (`subscription_ended`), at most 20 in one claim. **R-6c must** still ask the binding itself (the tuple, or `view` on the node) before it calls the app |
| The deploy check | `422` | Also at the publish of a preview, because the other app may have changed since. Not at a rollback: the way back must not depend on another app. An entry that matches nothing then gets nothing. A binding to a database, or to an API without events, is `422` too |
| 20 subscriptions to one topic | `409` at the 21st | Built, hint `too_many_subscriptions`, for topics of apps. Ruum's own events have no such limit yet: R-6e decides |
| Names that look like Ruum's own topics | open (section 14) | **Reserved**: a new `events` API may not be named `node` or `version` (`422`, code `api_name_reserved`). A version from before keeps such an API: it has no topics, so it publishes nothing, and a publish of a stored preview and a rollback do not run this check. `http` APIs may have the names, because they make no event |
| What a person sees before a publish | not named | `getAppDeploymentChanges` has `subscriptions_changed` (binding, topic, and the path before and after). The web page does not show it yet: R-6f2, before the switch |
| Approvals of agents' publishes | not named | As before: an agent cannot publish a change of subscriptions (`events_need_a_person`). The bound content did not change, so `BOUND_VERSION` stays 5 and requests that wait stay good |
| "The deploy record shows it" (3.2) | a subscription that starts late | Not built. The log says it. R-6d1 can compare the live manifest with the rows |
| A trash whose hook has not run | not named | The subscription is still active for a moment, so an event of that moment is kept. It is delivered only after a restore and a new publish, within 7 days. **R-6b3 may** ask the run gate for the receiver if that is not wanted |
| The switch | a setting (section 9) | Still only `set_events_enabled` in tests. R-6b3 adds the setting |

## 17. As built: R-6b3 (publishing; card EVTB3)

Code: `RuntimeApiService::publish_event` in `crates/ruum-core/src/apps/runtime_api.rs` (the core's internal route `POST /event`),
`AppEvents::publish`, and `publish` in `crates/ruum-runtime-api/src/api.rs`. No migration. The delivery is section 18.

| Subject | This page | Built |
|---|---|---|
| The switch | `RUUM_APP_EVENTS` | Two, both off by default: `RUUM_APP_EVENTS` of the core and `RUUM_RUNTIME_APP_EVENTS` of the runtime API. One chart value, `apps.events.enabled`, sets both |
| Off, or off again | `503` | Every answer as before this card: `501` (`event_delivery_not_ready`), and a delegated token gets `401`. Nothing was stored, so "unknown" (`503`) would be wrong. `503` comes only when the core does not know the route yet |
| The publisher | the token | The app, the deployment and the person come from the verified token, in the core. The deployment must be the live one. A preview gets `403` and stores nothing, also no count |
| The topic | the live manifest | Only the list `topics` counts. A version without the list has no topics |
| The person of a delegated token | `on_behalf_of` | The person must still be in the workspace, else `401`. One audit entry (`app.event_published`: app, person, event, topic, number of subscribers) in the transaction of the event. A repeat, and an event without subscribers, write none |
| A delegated token that carries an agent | not named | `403`, nothing stored: an event and `event.schema.json` have no place for the agent or its scope, so the event would say that the person did it (design 3.4). A call of another app refuses the same (B-3b). To allow it, the event must name the agent first |
| `on_behalf_of` at the receiver | no right | The publish asks that the person is in the workspace, not that they may still use the publishing app. **R-6c must not** treat `on_behalf_of` as proof of access |
| The same key for another person | not named | The first event again, which names the first person, and no second audit entry. The person is not part of the comparison: an app may repeat a call with its workload token after the delegated token has ended, and that must not be `409`. The contract says so |
| A release during a publish | not named | Accepted: the live version is read just before the transaction of the event, not in it. An event that races a release can have the topic and the scope of the version that was live at that moment, as if it came a moment earlier. The subscriptions are read in the transaction |
| Refused publishes over all servers | not named | The rate of the core counts only accepted events, so refused ones are bounded for each process of the runtime API: with N replicas N times the numbers above. They cost other apps of the same workspace time, no other workspace. **To do before the switch goes on for people**: a bound over all servers, or a measured decision that this is enough |
| The size of the audit log | not named | One entry for each stored event of a person, at most 600 a minute for an app; it is not in the storage cap and stays when the event is gone. **To decide before the switch goes on for people**, together with `app.api_call` |
| The limiter of the runtime API | comes first | 600 a minute per app and 1,200 per tenant in each process. It counts every publish of a live app, also a refused one, before the body is read. The rate of the core, which holds over all servers, counts accepted events |
| Room | `MakingRoom` | Tried at most 4 times and for 2 s, then `503`, hint `event_not_stored`, `Retry-After: 1`. `StorageFull` is `429` with `Retry-After: 60` |
| Subscriptions that match one event | 20 at the deploy, "a few more do no harm" | One publish goes to at most 50. With more nobody gets it: `409`, hint `too_many_subscriptions` |
| The warning at 80 % | a warning | One log line of the core (target `ruum::app_events`, with the tenant) each time the storage of a tenant passes 80 %. Nobody in the workspace sees it yet: R-6d2 or R-6f1 |
| Erasure without Postgres | R-6b3 must call `erase_person` | The memory store of members calls it when a member is removed. The upkeep also runs there |
| A receiver in the trash whose hook has not run | R-6b3 may ask | Not asked: the event waits, and is delivered only after a restore and a new publish within 7 days |
| `traceparent` | the trace context | Kept with the event when it is a whole one of version 00; else left out |

## 18. As built: R-6c (the delivery; card EVTC)

Code: `crates/ruum-core/src/apps/events/delivery.rs` (the core: claim, start, address, done, token, body, records),
`crates/ruum-runtime-api/src/events.rs` (the loop and the request to the app), the routes in `crates/ruum-api/src/internal.rs`,
`held` and two outcomes in the event store. No migration. The switches stay off.

| Subject | This page | Built |
|---|---|---|
| Who runs the loop | the runtime API | Each process with `RUUM_RUNTIME_APP_EVENTS=on` and the credential of the job scheduler (`RUUM_RUNTIME_JOBS_TOKEN_FILE`), which opens the four routes too. The core claims and starts nothing while `RUUM_APP_EVENTS` is off |
| The right of the receiver | `start`: binding row and scope tuple | `start` asks before and after the wake, `address` before **each** connection (this answers "Open" 5). Each time: may the live deployment run (`apps/run_gate.rs`), has its manifest the entry, is there an active binding row with the name, target, API and scope, does the relationship store agree. The subscription row alone is never enough |
| A row without its relationship | not named | No request, and the delivery waits 30 s: the relationship can come a moment after the row |
| An event from before the binding | 3.2: a binding that comes back gives nothing from between | Dropped (`before_binding`) when the delivery was stored before the active binding row was made. **This is wider than 3.2**: a release that changes the scopes or the target makes a new row, so what waited before it is dropped too, also when it only got a scope more. Of two active rows with one name (in the middle of a release) the older one counts. The rule compares `queued_at`. Redelivery and replay make or renew that time (`clean` ends by the same column), so the rule did not hold for them. **Since R-6d1** it compares the time of the event (section 19) |
| A release between `start` and the request | the next try goes to the new one | `start` names the deployment, `address` gives only the address of that one. Else no request; the event comes again after 30 s |
| The app did not listen within 40 s | not named | Nothing was sent: no attempt counts, and it is a look at an app that does not start (30 s, doubling to an hour) |
| A stored event that does not open | not named | A failure that counts (`unreadable`), so it ends as a dead letter; the core logs its IDs |
| A fault of Ruum at `start` (the database, the key store, no token key) | not named | No attempt counts. The keys are read before the delivery starts, so the runtime API asks again in the same claim; else the event comes again after 30 s |
| An event whose publisher is not the target of the subscription | cannot happen | Ends as a dead letter, and the core logs an error |
| The answer of `start` got lost | not named | The event was not sent. `start` says `not_claimed` to the repeat, and the event comes again after 30 s. No attempt counts |
| The server stops | not named | It claims nothing after the signal, gives back what it did not send, also from a claim that was on its way, and waits up to 25 s for the rest. Both switches must be on for this handler to exist. The general stop of the servers (card SERVSAFE) should replace it |
| `Retry-After` | respected | Only as a number of seconds |
| A claim | one transaction | A delivery of a lost scope ends in a transaction of its own. A round stops after 3 s, also while it ends leases that ran out, and goes on with the next tenant in the next round |
| Polling | 1 s | And at once when more is due, at most every 50 ms |
| Records | each try; the first dead letter and the pause at most once an hour | Each try that called the app. "Not ready" and the two errors at most once an hour for each subscription **and core process**. A dropped event writes none. A try that ended with its lease (a server was killed) writes none |
| Dead letters without a record | 3.8: an error record for the first one of a subscription | Only a dead letter that the answer `done` makes has one. **Four kinds have none**: an event that waited 7 days (`expired`, the clean-up), one over a full backlog (`backlog_full`, the publish), one whose last lease ran out (`lease_ran_out`), and one whose scope the binding lost (`subscription_ended`, the claim). So an app can lose events and its owner sees nothing in its logs |
| Lost records | not named | Written on the side, 5 s each, 64 at a time for deliveries and 64 for published events, of all tenants. A slow log store loses records, never events. A remark whose record got lost is made the next time |

Numbers (all provisional): 128 deliveries at a time for a process, 4 for a tenant, 1 for a subscription; 32 in a claim; an
answer of 30 s and 64 KiB; a token of 60 s, made after the wake; leases of 150 s before and 240 s after the start. Each
has its reason at its constant.

**What stays open by design.** Between the answer of `address` and the connection (at most 0.9 s) a binding can end and an address can
move, as for a direct call. A request that was sent goes on when the binding ends.
The time of a binding row is the start of the transaction that wrote it. An event that is published between that start and the
commit, while a late sync kept the old subscription active, counts as "after" and is delivered once the new binding is there.

### Before the switch goes on for people

Work:

1. A web page that shows dead letters (R-6f2). The operations and the command are there (R-6d1, section 19). The web page must also show `subscriptions_changed` before a publish (section 16).
2. Done (R-6d2, section 20): the meters and alarms, and a budget of their own for redeliveries, replays and dry runs.
3. The measurement of the claim and the publish with many tenants (R-6g), then the numbers above again. Also with receivers that answer fast: a
   replica then claims up to 20 times a second, and each claim reads the queues of all tenants.
4. Done (R-6d2): the owners and admins of a space get a mail when events that its apps did not take use 80 % of its storage.
5. A bound on refused publishes over all servers, or a measured decision that the bound of each process is enough.
6. The SDK helper that checks the token (`events.receive`, R-6f1), so that no author forgets it.
7. The stop signal joined with SERVSAFE, and a look at the keeper of always-on apps: its sandboxes take places too. SERVSAFE comes first: until
   then the process ends 5 s after the signal when no delivery runs, also when a job or a call between apps still goes on.
8. Many tenants with slow receivers. One tenant holds at most 4 of the 128 places of a replica, each for up to about 160 s, so 32 tenants whose
   apps never listen or answer late stop the delivery for all others. **Since R-6d2** a quarter of the places is only for tenants that hold none
   (section 20). Still to do: measure it, and how many tenants one person can make (R-6g).
9. Done (R-6d1): a person sees a count by reason for each subscription, also of the four kinds of dead letters that have no record. The people of a space are still not told without looking; the alarm of R-6d2 is for those who run Ruum.
10. Done (R-6d2): an app that stays in the trash or suspended, over its cap, or without its relationship is looked at after 30 s, then less and
    less often, at least every 10 minutes.

Decisions of the owner:

11. Events and visitors share the sandbox places of a space ("Open" 1). One event an hour also keeps an app awake for a part of each hour.
12. The drop of events from before the binding row, also after a release that only adds a scope (the table above).
13. A receiver that stays broken fills the room of its space, and then the publishers of the space stop ("Open" 3).
14. How long the audit entries of published events are kept (section 17).
15. Events that were accepted after the last backup are lost after a restore ("Open" 6).
16. An app in the trash publishes nothing more, but what it published before is still delivered. Is that what a person expects who stops an app so?

To measure with full spaces (R-6g), and then the numbers again:

17. How long a replay of 10,000 events holds the row that publishes need, and whether it must go in steps.
18. The search of the alarms (all spaces, once a minute on each server), the daily meter of bytes, and the look for the mail of a space that is
    nearly full. Also whether paused subscriptions and dead letters should count by space.

Order of the release: first a release with this code and the switches off on **every** server, then the switch in a later one. A rollback then
always finds a release that knows the routes. "This code" includes R-6d1 (section 19). A server with R-6c but without R-6d1 compares the time of
the delivery with the start of the binding, and a redelivery renews that time: it would deliver an event from before the present binding. So the
switch goes on only when **every** server has R-6d1, and a rollback while the switch is on must not go behind R-6d1: turn the switch off first,
on every server. A second-model review of the cards R-6b3 and R-6c comes before both.

## 19. As built: R-6d1 (dead letters, redelivery and replay; card EVTD1)

Code: `crates/ruum-core/src/apps/events/resend.rs` (who may, the requests, the answers), `resend.rs` of both stores, the routes in
`crates/ruum-api/src/routes/apps/events.rs`, `ruum app events` of the CLI. No migration. The switches stay off; the lists and the
three actions do not ask for the switch, because a person must be able to see and delete what is there after it went off.

| Subject | This page | Built |
|---|---|---|
| An event from before the binding | 18: the time of the delivery | The delivery compares `app_events.published_at` with the start of the active binding row. That time is never changed, so a redelivery and a replay stay undelivered too. It is now the clock at the insert, after the locks of the subscriptions, not the start of the transaction |
| The checks of the delivery | asked again | An action only makes deliveries wait. Nothing else was added to the loop: the switch, the live version, the run gate, the binding, its scope and the relationship are asked as for a new event |
| Who | lists `edit`, actions a person with `manage` | The same. Agents read the lists and get `user_required` for the actions, before anything else is said. Share links get neither |
| The release that this needs | 18: "a release with this code" | Every server must have R-6d1 before the switch goes on, and while it is on. The order of the release at the end of section 18 says why |
| What can be redelivered | dead letters | A dead letter of this subscription whose event was published since `active_since` and since the start of the present binding row, is at most 21 days old (7 that an event waits and 14 that a dead letter is kept), and has a scope that the subscription still has. The attempts start at 0 |
| `delivery_ids` that do not fit | "R-6d1 must fix one answer" | `200`, and they are not counted. Unknown, not dead, of another subscription, app or space, too old: all the same. A subscription of another app is `404`, as one that does not exist |
| Letters from before the present binding | 18: the delivery drops them | An action leaves them out and does not count them, also in a dry run. A release that only adds a scope makes a new binding row and keeps the subscription with its `active_since`, so the delivery would drop each of them, and the person would lose the letter without a word. They stay listed until they are 14 days old, and discard deletes them. Of two active rows of one binding the newer counts. Without an active row nothing more bounds the action: the delivery then ends as `subscription_ended`, which is a dead letter again |
| The range of a replay | not named | `from` and `to` are read in UTC. A time that leaves the years 0000 to 9999 there is `422` with its pointer |
| What can be replayed | delivered events of the last 7 days | The same, when the content is still there and no delivery of the event waits for the subscription. `dry_run` writes nothing and holds no lock |
| Bounds of one call | not named | 1000 dead letters, 10,000 events. `all` takes the oldest and says `more` |
| The room | not named | Redelivered and replayed events count in the backlog of the subscription (`429`, hint `event_backlog_full`), and the rows of a replay in the storage of the space (`event_storage_full`); older events make room as in a publish |
| The rate | not named | **Since R-6d2** a window of the app itself, never the one of new events (section 20; hint `event_rate`). A call is admitted while the window has room and may then overfill it once; then further calls for this app wait for the rest of the minute |
| How long an app keeps IDs | "now: 30 days" | 30 days, and it is a bound now: 21 days and 7 days of waiting are 28 |
| The audit entry | one entry with the count | One journal entry on the app in the transaction of the action (`app.events_redelivered`, `_replayed`, `_discarded`): person, subscription, count, and the range of a replay. The audit log shows journal entries, so there is no second one. Nothing changed: no entry. In the changes feed it needs `edit` on the app |
| What the lists leave out | not named | The content. Dropped deliveries. Every delivery of Ruum's own events (`source: node`), and its counts: R-6g makes them, and must first check that the person sees the file. `state` and `paused_until` are shown for them too, and a pause says that at least 5 events came: R-6g must look at that as well |
| Dead letters without a record | 18: a count | `dead_reasons` of `listAppEventSubscriptions`: a count by reason, with `expired`, `backlog_full`, `lease_ran_out` and `subscription_ended` |
| Ended subscriptions | not named | Shown while they have rows. Redeliver and replay are `409`; discard works. An app in the trash is the same |

**Not built:** the comparison of the live manifest with the rows (the table of section 16, "The deploy record shows it"); it stays for R-6f2.

**For the owner.** R-6d1 counted a replay in the rate of new events of the space. R-6d2 gave it a window of its own (section 20), so the release
that turns the switch on must have R-6d2 on every server.

## 20. As built: R-6d2 (meters, alarms and budgets; card EVTD2)

Code: `crates/ruum-core/src/apps/events/watch.rs` (the alarms), `postgres/look.rs` (what they read, and the mails), `resend.rs` of both stores (the
budget), `crates/ruum-core/src/usage/` (the meters), `crates/ruum-runtime-api/src/events.rs` (the places). Migration `0110_app_event_budgets.sql`,
expand only. The switches stay off.

| Subject | This page | Built |
|---|---|---|
| The budget of redeliveries, replays and dry runs | "a budget of their own" | A window of a minute **for each receiving app**: 1,200 events. Each call costs 60 before it reads anything, also a dry run, a call that finds nothing and one for an ended subscription, so there are at most 20 calls in a minute. An action first searches without a lock. Only one that has something to send or delete takes the row that publishes need, asks the budget again, and then looks only at what it found. So a call that is too large, finds nothing or has no budget holds up no publish. A call is admitted while the window has room and may overfill it once, as before. Nothing of it counts in the two rates of new events, and a publish never counts here. Discard is free. The backlog and the storage still bound what is sent again. Over it: `429`, hint `event_rate` |
| Meter: events accepted | per app and day | `event_messages`, for the publisher: accepted, not repeated, with a subscriber. Without one nothing is stored and nobody pays |
| Meter: deliveries tried | per app and day | `event_deliveries`, for the receiver: each try that called the app, also a failed one, and a started one whose server never said how it ended. An app that was not called costs nothing |
| Meter: bytes stored | per app and day | `event_bytes`, for the publisher: a snapshot once a day with the one of the storage. An event is its content, 512 bytes, and 512 bytes for each of its deliveries; all apps together are what the limit of the space counts. A delivery of Ruum's own event counts for its receiver |
| Where a person sees them | not named | `events` of `AppUsage` (`getTenantAppUsage`): the sums of the month, and the stored bytes now. It is absent while the switch is off |
| The warning at 80 % | "a warning" | A mail to the owners and admins of the space (at most 20, owners first) whose address their identity provider confirms, at most once in 7 days while it stays over 80 %. **Only what a publish cannot free counts**: events that wait or are dead letters, with all their deliveries. A space that publishes much is always full of delivered events; they go when room is needed, and nobody has to do anything. When nobody has such an address, the server asks again a day later. The server looks once a minute. It names the space and the numbers, no app and no topic. A person who lost the role before the mail goes out gets none. Only with Postgres: the mail outbox is there |
| Places | 128 per replica, 4 per tenant | A quarter of them is only for spaces that hold no delivery: with only those left the runtime API asks with `idle_spaces`, and the core gives one delivery to each space that holds none. A core of an older release does not know the word and gives to any space, as before |
| An app that may not get events now | a look each 30 s | The waits double from 30 s to 10 minutes (an app that crashes: to an hour). An app that comes back gets its events within 10 minutes. A success or a real failure starts the count again. A fault of Ruum and a full server stay at 30 s |
| Alarms | age, bytes, leases, paused | The table below. One line at the level ERROR of the target `ruum::app_events` whose text begins with `alarm: `, at most once an hour for each alarm and server process. `deploy/staging/ops/error-log-check.sh` fails on one, whatever its threshold. No space, app or topic is in it |

| Alarm | At (provisional, not measured) |
|---|---|
| The oldest due delivery had no turn for | 15 minutes |
| Stored bytes of all spaces | 1 GiB |
| Paused subscriptions | 10 |
| Subscriptions with a dead letter in the last hour | 10 |
| Leases that ran out, in 10 minutes and one process | 10 |
| Claims that failed, rounds that ran out of time, and leases that could not be ended, in 10 minutes and one process | 5 |
| Records for the logs of apps that were lost, in 10 minutes and one process | 10 |
| The state could not be read | 3 looks in a row |

The age counts from the end of the last turn of the subscription: a long backlog that moves raises nothing. Paused and dead letters count by
subscription, so one broken app raises nothing either.

**Order of the release.** During the rollout a server of the release before counts a replay in the window of new events and does not write
`served_at`. Neither does harm while the switch is off.

**What stays open.** The numbers are not measured (R-6g). An alarm is a line that the check of the logs finds when somebody runs it; nothing sends it
to a person yet (backlog ERR1-3).
