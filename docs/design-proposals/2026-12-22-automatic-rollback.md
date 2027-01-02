# Design: automatic rollback of a bad app release (W-3c, second design)

> **Status: proposal of 2026-12-22, not decided and not built, except where a decision record says so.** Question 1 is answered: no, one visitor's crash may not cause a rollback (decision 0011-3). Backlog T-457.
> **Card W-3d of this proposal is built (run 54), with two changed rules.** A pass proves a release only when its reason
> is `clean`, not null: a server of an older release writes null also when the setting is off. A rollback does not take over
> the proof of the release that it copies, because a person can go back across a migration.
> **Card W-3f1 is built, off by default** (`RUUM_APP_START_CHECK`; `docs/STEP3.md`, "The start check"). Two rules are added: the
> check starts nothing beside an instance that the slot does not name, and a replaced crash is kept for the watcher.
> **Cards C-W3C, W-3s and W-3e are built (run 59).** Open: W-3f2 and U-W3C. "5 people in the hour before" is
> built as 5 people in one slot of one gateway (15 minutes) of that hour, because a sum would count one person several times.
> `docs/DESIGN.md` and `docs/STEP3.md` win where they differ. Card IDs are placeholders and numbers are first guesses.
> "Panel" files are the working files of the agents and are not in this repository. The steps that show how an
> open security fault can be used were left out here; they are in the panel copy.

Written 2026-12-22 on `origin/main` = `3ab39b5a`. Design only: nothing was built, run or measured.
Paths are relative to `ruum-server/`. "By reading" means followed in code, not reproduced.
**Corrected by a critic on the same day.** Section 10 lists each change and what stays open.

## 0. Read this first: W-3c is already merged

The task says that three rounds were refused and that the card is open. That was true up to run 30.
**Round 4 (`s3/w-3c-r4`, `d2dc2c7a`) was approved and merged in run 31**, with migration 0040. It is
in the checkout and it is **on by default**. T-226, T-237 and T-246 are closed
(`docs/backlog/2026-12-15-run31.md:21-27`). T-247 (now T-259) and T-248 are open follow-ups.

So this is not a design for a new feature. It answers: is the merged rule the right one, and what
must change? Short answer:

- **Keep** the release machinery (claim, live switch, issue). It took 15 Kimi rounds and it holds.
- **Change what may pull the trigger.** One visitor can still force a rollback today. The merge did
  not remove that; it wrote it down as an accepted limit (W3C-D2), and no person has confirmed it.
- **Change where it goes back to.** Today it can go back to a release that is known to be broken.
- **Add a suggestion to a person** for every case that the platform cannot prove itself.

## 1. The problem

### 1.1 What exists

| Part | Where |
|---|---|
| Watch of 15 minutes after a forward publish, made in the release transaction | `crates/ruum-core/src/apps/store/postgres.rs:2254-2270` |
| Watcher: every 15 s, claim with a token, decision, release as its own task | `crates/ruum-core/src/apps/rollback.rs` (1,755 lines) |
| Release: the person's rollback path under the live switch | `crates/ruum-core/src/apps/deployments.rs`, `go_live_as` |
| `5xx` counts per visitor, in slots | `crates/ruum-gateway/src/metrics.rs` |
| Rules | 5 visitors with an error, over 1 %, 3 times the hour before; **or one crash; or one `Unhealthy` reading** (`rollback.rs:109-113`) |

### 1.2 Why the rounds kept failing

| Cause | Evidence | Lesson for this design |
|---|---|---|
| **The trigger is input that visitors make.** Requests, then "signed-in" accounts, then one person on five gateways each forced a rollback. Good requests could also hide an outage. | Kimi round 1 findings 2 and 3; round 2 findings 1 and 2 | Do not count harder. Let the platform make its own evidence, without a visitor. |
| **A poll decides, and a release of up to 15 minutes acts.** The decision can be stale while hooks, grants and starts already changed things. | Rounds 4, 5, 7, 8, 10, 11, 13, 14: missing owner token, unfenced release, revoked bindings, hold that ran out, tries not counted | Keep the fenced release as it is. New code only decides; it never adds a second way to release. |
| **Each fix added a shared resource** (visitor budget, retry queue, report batch), and that resource needed its own fairness and limits. | Rounds 2, 3, 4, 7 | Add no new queue or budget across tenants. Bound the work per publish. |
| **"A visitor must not force a rollback" was tested only for `5xx`.** The crash and health rules kept a threshold of one. | `rollback.rs:43-54`, W3C-D2 | State one rule for all signals and test it for all signals. |

### 1.3 What is still wrong on `main`

Known or already reported elsewhere:

- **K1. One visitor can force a rollback.** One request that crashes the app, or that blocks it past
  its health limit, is enough, also when the old version has the same bug (W3C-D2).
- **K2. A crashed app is not started again** for about 15 minutes (`panel/deep1/runtime.md`,
  RUNTIME-2). Today's rollback on one crash hides this gap. **RUNTIME-2 must land before the
  crash rule changes**, or a crashed app stays down longer than now.

New findings of this design. I searched the backlog, the `t5` and `run42` files and found no row:

| ID | Severity | Finding | Scenario |
|---|---|---|---|
| **W3C-F1** | High | **The rollback target is just "what was live before", good or not.** `previous_deployment_id` is the live deployment at the publish (`postgres.rs:2254-2270`). Nobody checks that it ever worked. | A works. B is published and is broken. At minute 5 a person publishes C as a fix. B's watch ends as `superseded`. C crashes once. Ruum goes back to **B**. A rollback is never watched, so the app stays on B. The same happens after `migration_blocked`: B has a migration and crashes, C has none, and C goes back to B. |
| **W3C-F2** | Medium | **A migration that was run directly is not seen.** `rollback_crossed_runs` (`deployments.rs:1182`) reads only the migrations recorded on deployments. `applyDatabaseMigration` on the live database writes `database_migrations` and no deployment. | A person renames a column on the live database, then publishes B, which needs the new name. B crashes once. Ruum puts A back on the new schema, and A fails for everybody. This breaks the rule "never automatic across a migration". |
| **W3C-F3** | Medium, by reading | **A pod that Kubernetes removes can count as an app crash.** (The runtime side of RELIABILITY-6, which covers the gateway's counts.) `kube/pod.rs:806-829` looks at the terminated container before `deletionTimestamp`, and it knows only the pod reason `DeadlineExceeded`. A drained or evicted pod whose container ended with any code (143, 137, or the 0 or 1 of the app's own `SIGTERM` handler) is `Completed`, and `is_app_crash` (`rollback.rs:424`) takes `Completed` with any code. | A node is drained during an upgrade. If a status read falls between the end of the container and the removal of the pod, an app published in the last 15 minutes is rolled back. For an eviction the failed pod can stay, so the read is likely. |
| **W3C-F4** | Medium | **No traffic before means "0 % errors before".** `error_rate()` gives 0 without visitors (`store/mod.rs:548`), so the "3 times" test always passes. | An internal app is quiet at night. A good release goes out at 07:55. At 08:00 five colleagues meet a bug that A has too. Ruum rolls back the good release. |
| **W3C-F5** | Medium | **Partner keys and calling apps count as full visitors** (`metrics.rs:303-306`). | (panel) |
| **W3C-F6** | Medium | **An app with bindings is never started with its live bindings before visitors reach it** (`deployments.rs:1475-1480`). This is the most likely bad release, and the first visitor finds it. | B reads a column that exists only in the preview's branch. The preview is green, the publish is green, live is down. With no visitors in 15 minutes nothing starts, so the watch passes. |
| **W3C-F8** | High for this design, by reading | **A crash also counts as a `5xx` of every visitor who meets it.** The gateway calls `record_gateway_5xx` for `Route::Crashed` and `Route::NotRunning`, for no connection, and for a timeout without a body (`ruum-gateway/src/lib.rs:785-797,817`, `proxy.rs:623,659`). | So the crash rule and the error rule must change together. |
| **W3C-F7** | Low | **The person hardly sees it.** The web UI has only the badge "Taken back" (`web/src/pages/apps/status.ts:69`). The banner of APP-15 and the setting are not built. | The owner opens the app, sees an old version and no reason, and publishes the bad one again. |

Two limits to know: a **static** app has no server signal at all (its `5xx` are platform errors and
are rightly not counted, `metrics.rs:428`), so it is never rolled back. A **public** app with only
anonymous visitors is never rolled back on `5xx`.

## 2. The options

| | Option | Visitor can force it? | What it protects | Cost and risk |
|---|---|---|---|---|
| **A** | **Keep as built**, confirm W3C-D2 | **Yes**, with one crashing request | Crashes and clear `5xx` | No work. F1 to F6 stay. |
| **B** | **Remove it**; a person rolls back | No | Nothing at night or with no owner near | S. Removes about 10,000 lines including tests. Goes against design 9.6 and 19.1 and decision 0006-17. |
| **C** | **Only suggest**: detect, open an issue, one button | No. A visitor can only cause a message | Nothing until a person acts | M. Simple and safe. An app that cannot start at 02:00 stays down until morning, although the platform knows the answer. |
| **D** | **Prove it, else suggest**: the platform starts the live instance itself and keeps visitors away until it is healthy. It rolls back only when that start fails twice, or when the app answers `5xx` to at least five of the workspace's own people. All else is a suggestion. | Only by making the new release unable to start for everybody (section 5) | Releases that do not start (F6), outages seen by the team; the rest by a message | M to L. Reuses the start path and the release path. One extra start per publish, only for a node22 app with bindings. |
| **E** | **Canary**: old and new run together, traffic moves in steps | Yes, unless evidence is per person as in D | Also slow and partial errors | L or more. Two live versions share one live principal, one set of grants and one schema. The binding model has one live release. Too few visitors per app for statistics. |
| **F** | **Full check before the switch** with live bindings | No | F6, before any visitor is hurt | L. Best idea in theory. But live credentials exist only for the deployment that is live (`bindings/database.rs:755-778`), and live grants follow the release. It needs a change of the security model of B-1. |

## 3. The choice: D

**Why.** The refusals had one root: visitors made the evidence. In D the strongest evidence is made by
the platform, on an instance with no route from the gateway. The harmful half of A goes away, and the
useful half stays: a release that cannot start is taken back in minutes with nobody awake.

- Not A: K1 and F1 can turn a small problem into a worse one.
- Not B or C alone: decision 0006-17 and design 19.1 want this layer without a person. C is part of D.
- Not E or F now: both need two releases with live rights at once. F stays the better long-term goal;
  D's check moves before the switch with few changes if bindings ever allow it.
- The release code is **not** rewritten. It converged after 15 rounds, and a rewrite restarts them.

### 3.1 Trust rules

1. **Automatic only on proof.** Proof is (P1) a failed start check by the platform, or (P2) `5xx` answers
   that the app itself gave to at least five of the workspace's own people. Nothing else releases.
2. **A visitor's effect is only a hint.** A crash, a failed health check or an anonymous error may
   start a check or a suggestion. It never starts a release.
3. **Only back to a proven release**, never across a migration, never with a new grant.
4. **A platform fault is never proof.** If Ruum cannot tell, it does not act. Right before each automatic
   release Ruum reads once from every bound database over its own connection. No answer: no release.
5. **A person wins.** A publish, a rollback or the setting "off" ends the automation for that release.
6. **At most one automatic release per publish**, and a rollback is never followed by another one.
7. **A hint never disarms the proof.** After a suggestion the watch goes on, so a visitor cannot use up
   the protection by crashing the app early.

## 4. The exact behaviour

### 4.1 Signals and what they may do

| Signal | Source | Effect |
|---|---|---|
| **P1** start check failed twice | an instance that the platform started and no visitor reached | automatic rollback |
| **P2** the **app's own `5xx`** for 5 or more **people**, share over 1 %, at least `error_rate_factor` times before, **and** enough data before | gateway counts (`record_upstream`) | automatic rollback |
| P2 without enough data before | gateway counts | suggestion |
| Floor reached only with gateway errors (crashed, not running, no connection, timeout), partner keys, agents or calling apps | gateway counts | suggestion |
| Crash of the live instance | runtime | start check. Fails: P1. Passes: suggestion after 3 crashes |
| `Unhealthy` for 2 minutes without a break | runtime | Ruum stops the instance, then a start check. Fails: P1. Passes: suggestion |
| Anonymous `5xx`, browser events, `4xx`, `Killed`, `TimedOut`, gateway capacity `503` | | nothing, as today |

"People" are signed-in people whom the workspace admitted (`SessionInfo.admitted`). Partner keys, agents
and apps stay in the share but do not count to the floor (today all of them are full visitors,
`metrics.rs:293-307`). "Enough data before" is 5 or more people in the hour before the publish, on the
deployment that this publish replaced (`previous_deployment_id`). It is **not** the target of 4.3.

### 4.2 The start check

A start check is **the start of the live instance itself, done by the platform and kept from visitors
until it is healthy**. It is not a second copy beside the live instance. A second copy is wrong here:

- A database role of a binding allows 5 connections (`app_connection_limit`, `ruum-dbengine`
  `postgres/mod.rs:131`). A healthy live instance with a normal pool can hold all 5. The copy then ends
  with "too many connections", twice, and Ruum takes back a **good** release. The copy can also take the
  connections that visitors need. An app that takes a lock at start fails in the same way.
- A build slot is not free either: a workspace has **one** by default (`apps/limits.rs`,
  `DEFAULT_BUILDS`). The check would hold it just when a person publishes the fix, and that publish
  answers `429`.

So the check works through the shared sandbox slot (I6-15):

1. **When.** Right after a publish it runs only for an app **with bindings**. Without bindings the publish
   already started this image as live before the switch (`deployments.rs:1475`); that counts as `ok`. It
   starts at least 5 s after the release commit, because the binding rows are written after it
   (`sync_live_bindings`). If the live bindings are not complete, the result is `unknown`.
2. **A live instance that is `Running` and `Healthy` for 10 s is an `ok`.** Nothing is started. While a live
   instance runs and is not healthy yet, the watcher waits for the next tick.
3. Else (no instance, or an ended one) the watcher claims the slot like the directory
   (`claim_sandbox_slot_within`, `replaces` = the ended instance), starts `server_spec` with the claim's
   pending ID, and **keeps the claim** until the result. Visitors get the page "starting" meanwhile, as in
   any start. The store has no call that renews this lease: the card adds one.
4. On `ok` the claim ends with this instance, and it serves. On any other result it is stopped, and then
   the slot is freed. An orphan of a dead server is stopped by the slot's own rule for abandoned starts. So
   the gateway, `live_instance` and the sweep need no exception.
5. The start takes a sandbox place of the workspace (LIM-1), as the first visitor's start does, and no
   build slot. No place: `unknown`.
6. Result:

| Result | When |
|---|---|
| `ok` | healthy, and still healthy 10 s later |
| `failed` | the app ended by itself (`is_app_crash`), or the driver says `Unhealthy` |
| `unknown` | everything else: the runtime refused, image not found, no place, pod removed, `Killed`, `TimedOut`, `Stopped`, the supervisor's own failure (exit 125, RUNTIME-2 point 6), runtime not readable, a bound database does not answer, the wait is over without a verdict of the driver |

7. **Proof needs two `failed` results** from two different instances, at least 30 s apart. One `ok`
   sets the count of failures back to 0. An `unknown` changes nothing.
8. **One start is one step.** It runs as its own task, holds the claim of the watch, records its one result
   and gives the claim back. The next tick decides about the next start. So no task lives longer than one
   start (about 3 minutes at most).
9. At most 6 starts per watch, at least 30 s apart. The first 2 are reserved for the check after the
   publish, so visitors cannot use them up.

`start_and_check` (`deployments/node22.rs:682`) cannot be used as it is. It gives `crashed` for every
`Exited`, also `Killed`, and `not_ready` when the runtime was slow. The check needs its own small loop that
reads the state, the exit reason and the health.

With RUNTIME-2 a visitor's request can start the instance before the check does. In a crash loop the
back-off of RUNTIME-2 holds visitors back, and the check may start during that back-off.

Static apps have no start check; their watch counts as checked (`ok`). For an app with bindings and no visitors, the code now starts once after
each publish. The documentation for app authors must say it. This instance keeps a sandbox place (4 per
workspace by default) until it idles out after 15 minutes.

### 4.3 The target

The target is the **newest live release before this one that is proven**. It is computed when it is needed
and again under the live switch. It is a value of its own: `previous_deployment_id` keeps its meaning,
because the error rate "before" is read from it. A live release is proven when one of these is true. All
of it is in tables that exist, so there is no new column and no backfill. (An old replica in the middle of a rollout can still write
`passed` without a reason; accepted.)


- its watch ended `passed` and `reason` is null. From W-3d on, a watch that passes with the setting off
  gets the reason `setting_off`. From W-3f2 on, one that passes without an `ok` gets `not_checked`;
- it is a rollback (`published_from` is an older **live** deployment) and that one is proven;
- it has no watch (a first publish, or a rollback) and was live for 24 hours or more.

A `superseded`, `rolled_back`, `migration_blocked` or `rollback_blocked` watch never proves a release.
First publishes still get no watch.

**Effect that the person must see:** with quick publishes (A proven, then B, C and D within 15 minutes each)
a rollback of D goes to A and also takes back B and C. The issue and the banner name every version that is
skipped. The issue texts use `watch.previous_deployment_id` in five places (`rollback.rs:1153`, `1289`,
`1307`, `1320`, `1333`); they must use the target.

There is no target, and so no rollback but the issue and the banner (`rollback_blocked`), when: none is proven; the target stopped being live more
than 24 hours before this publish; an app-held binding is missing (as today); or **a migration
crossed**. A migration crossed when one of these is true:

- `rollback_crossed_runs` is not empty (as today); or
- `database_migrations` has, for a database that the live app is bound to now and newer than the target's
  publish, a row that is `applied`, or `failed` with the error `outcome_unknown` (new, F2); or
- a person restored such a database in place after the target's publish (`database_restores.in_place`; not
  the restore of a failed publish, which brings the old schema back).

The new rules are careful on purpose: they also block when the target ran well after that migration.

### 4.4 States

The watch keeps its table, claim, token **and its set of states**. A suggestion is a mark
(`suggested_at`), not a state. A new state would make the release before fail on every read of the table
(`postgres.rs:3719-3722`), and nothing needs one.

```text
publish commits
   |
   v
watching --(15 min over, no mark)------------------------------> passed
   |  \                                    (reason null = proven; else setting_off or not_checked)
   |   \--(hint not confirmed)--> watching + suggested_at --(15 min over)--> rollback_blocked
   |                                                                          (reason suggested)
   |--(P1 or P2)--> target ok, setting on, databases answer?
   |                    yes --> release under the live switch --> rolled_back
   |                    a database does not answer -------------> try again later, as any failed try
   |                    migration crossed ---------------------> migration_blocked + issue
   |                    no target, or the release is refused --> rollback_blocked + issue
   |
   |--(a publish, a rollback, or the app goes to the trash)---> superseded (no issue)
   |--(no usable reading until the deadline)------------------> rollback_blocked ("stopped watching")
```

| From | Event | To | Written in the same transaction |
|---|---|---|---|
| `watching` | release commits | `rolled_back` | live switch, `app.rolled_back`, old state `rolled_back` |
| `watching` | a person's release commits | `superseded` | the person's release |
| `watching` | end of window, last check `ok`, no mark | `passed`, reason null | |
| `watching` | end of window, no `ok` (only `unknown`, or one `failed`), no mark | `passed`, reason `not_checked`, no issue | |
| `watching` | end of window with mark | `rollback_blocked`, reason `suggested` | |
| `watching` | setting turned off | stays, does nothing, ends `passed`, reason `setting_off` | |

A second `failed` that is due at the end of the window may still run, up to `RELEASE_DEADLINE`.

**Two issues, not one.** Today the fingerprint is made from the deployment only (`rollback_fingerprint`),
and `open_rollback_issue` returns the issue that exists. After a suggestion, a real rollback would then
find the suggestion's issue, which says "Ruum left it live", and open nothing. The suggestion gets a
fingerprint and a column of its own (`suggestion_issue_id`). While the watch watches, each tick opens a
missing suggestion issue again; the retry of today reads resolved watches only (`postgres.rs:3460-3466`).

### 4.5 Failures and races

| Case | Behaviour |
|---|---|
| A person publishes while Ruum decides | The live switch and `expected_live` decide, as today. If the person is first, the watch is `superseded`. If Ruum is first, the person gets `409` and sees the banner. |
| A person publishes a fix while the start check runs | The publish does not wait: the check holds no live switch and no build slot. The check sees the new live deployment at its next status read, stops its instance and drops its result. |
| Two server replicas | One claim per watch, with a token, as today. The check's writes hold the same token. |
| A check outlasts the 60 s of a tick | It runs as its own task and renews two leases: the claim of the watch (`ClaimRenewal`) and the claim of the slot. It must record its own end. This was the mistake of T-246; test it first. If it loses one lease, it stops its instance and records nothing. |
| Other signals during a check | Not read, because the check holds the claim of the watch. At most one start long. |
| Server dies during a check | Both leases run out. The next start through the slot stops the abandoned instance (I6-15). The start is counted **before** it runs, so a check that kills its server does not repeat for ever. |
| A direct migration runs during the decision or the release | A direct migration writes its row only **after** the engine committed (only a publish's run writes an intent row first, `databases/migrations.rs:1539`). So a read alone, also one in the release transaction, misses a schema change that is already there. Under the live switch, right before the final write, Ruum takes the migration lock of each bound database (`lock_migrations`, 2 s), reads the rows and frees it, one after the other. Busy: a failed try, again later. The order live switch, then migration lock is that of a publish. A migration that starts after this read is the same as one that starts after the rollback: a person's act. |
| The restored release does not start either | One start check after the rollback, in the release's own task, best effort: a rollback has no watch, so nothing repeats it when the server dies. If it fails: an issue of its own, "the older version does not start either". No second switch. |
| **A shared database is down** | The app ends at start or answers `500`, which looks like the app's fault. The read before the release (rule 4) gets no answer, so nothing is released. |
| Many apps fail for another platform reason | No rule across workspaces (section 10, C7). The operator gets a metric: automatic releases and failed checks per 10 minutes, with an alert. |
| The database never answers the final write | Open, T-259. Not made worse. |

### 4.6 What the person sees

- **Rolled back:** the APP-15 banner, the row "went back by Ruum", and the issue, as designed. They name the
  version that is live now and the versions that were skipped (4.3).
- **Suggested:** a banner and an issue. Draft copy: "Version *14* has problems: *it stopped 3 times
  since 14:05*. It starts fine again, so Ruum left it live. [Go back to version *13*] [See issues]".
- "Go back" is the normal rollback with the normal rights. An agent's call still needs approval.
- The suggestion ends when another version goes live or its issue is closed. No new operation.

### 4.7 Numbers (all provisional, none measured)

| Number | Value | Now |
|---|---|---|
| Window; tick | 15 min; 15 s | same |
| People with an error; share; factor | 5; 1 %; 3 (setting, 1.5 to 20) | 5 **visitors** |
| People needed in the hour before | 5 | none |
| Failed starts for proof; time between | 2; 30 s | none |
| Wait for one start | the health timeout + 60 s (so at most 180 s). The driver says `Unhealthy` at the timeout + 10 s; a limit of 120 s would end the check before it for a timeout over 110 s | |
| Healthy time after the first healthy answer | 10 s | 0 |
| Starts per watch; time between | 6 (2 reserved); 30 s | none |
| `Unhealthy` before Ruum acts | 2 min without a break | 1 reading **rolls back** |
| Crashes before a suggestion | 3 | 1 crash **rolls back** |
| Oldest target | 24 h | none |
| Release limit; last start of a release | 15 min; 30 min after the window | same (P-210) |

With these numbers a release that cannot start is taken back about 1 to 3 minutes after the
publish with the default health timeout of 30 s, and about 7 minutes with the longest one (estimated from
the limits, not measured).

## 5. Threat model

| Attacker | Tries to | Result with D |
|---|---|---|
| Anonymous visitor, or an outsider with many accounts | force a rollback with errors, slow requests or crashes | Restarts, up to 4 more starts and a suggestion. No release: "crashed" pages and timeouts of colleagues do not count to the floor (F8). |
| The same, by **stored data** that crashes the app at start | force a rollback | **Possible.** The new release is then really down for everybody. The old one was proven minutes to hours before and the schema is the same, so going back is reasonable. If it fails too, there is one switch and an issue. Accepted. |
| The same, by overloading the app or its database so that the **app itself** answers `5xx` to five colleagues | force a rollback through P2 | **Possible**, once per publish. Accepted. Timeouts do not count. |
| Visitor | **block** a rollback with good requests, or by crashing early | No: people are counted, the first 2 starts are reserved, a suggestion does not end the watch. |
| Partner with many keys | force it | No: keys do not count to the floor. |
| Five people of the workspace together | force it | Possible, as today. Effect only in their own workspace. |
| Author of the app (untrusted code) | tell the start check from a real start, to pass it | Possible, and harms only their own app. The check is not a security control. |
| Another tenant | cause or stop rollbacks elsewhere | No: no shared counts and no rule across workspaces. A full cluster gives `unknown`. |
| Agent | release or gain rights through this path | No: the actor is the app, only bindings held now are kept, and nothing is granted. |

**Privacy.** No visitor identifier leaves the gateway. `release_watch` is for callers with `edit`, like `previews`. The issue and the API hold codes, counts and
IDs, never log lines or request data. **Cost.** The checks are charged to the app, not to a visitor.

## 6. Contract and schema changes

All additive (a contract change of its own, card C-W3C):

1. `App.release_watch` (nullable, read only; null for callers without `edit`): `deployment_id`, `state` (`watching`, `suggested`,
   `rolled_back`, `migration_blocked`, `rollback_blocked`; `suggested` is made from `suggested_at`), `signal` (`start_failed`, `error_rate`,
   `crashes`, `unhealthy`), `target_deployment_id` (nullable), `issue_id` (nullable), `at`. Open enums.
2. New event `app.rollback_suggested`: `deployment_id`, `target_deployment_id` (nullable), `signal`,
   `blocked_by` (nullable: `migration`, `no_proven_release`, `binding`, `no_data_before`). Actor: the app.
3. `app.rolled_back`: no new field. From W-3f2 on, `failed_check` means "the app did not start, twice".
4. Text of `AppSettings.auto_rollback` and `publishAppDeployment`: "one crash or one failed check rolls
   back" becomes section 4.1. `enabled: false` stops both releases and suggestions.
5. Internal metrics report: `people` and `error_people` per slot, default 0. `error_people` counts people
   who got a `5xx` **from the app** (`record_upstream`), not from the gateway. An older gateway then
   never reaches the floor, which is the safe side.
6. Migrations, expand only, each in the card that needs it:
   - W-3d: **none**.
   - W-3s: `app_rollback_watches` + `suggested_at`, `signal`, `suggestion_issue_id`.
   - W-3e: `app_gateway_metrics` + `people`, `error_people`.
   - W-3f1: `app_rollback_watches` + `check_starts`, `check_failures`, `check_result`, `check_at`.

   No new state and no null in an old column, so the release before can read every row, and no card waits
   for another one to be deployed. During a rollout an old replica can still claim a watch and use the old
   rule; accepted. Open branches already use 0047 to 0052, so the integration picks the numbers.

## 7. Cards

Order: W-3d and W-3p now, in parallel. C-W3C after the person's answers. Then W-3s, W-3e, W-3f1, W-3f2.
RUNTIME-2 before W-3f1. U-W3C can start on mocks after C-W3C. W-3s, W-3e and W-3f change `rollback.rs`:
one after the other.

```markdown
ID:          W-3d
Goal:        The automatic rollback goes back only to a proven release and never across a migration
             (W3C-F1, F2).
May change:  crates/ruum-core/src/apps/rollback.rs, apps/deployments.rs (rollback_crossed_runs and
             the check under the live switch), apps/store/* (reads, and the reason of `passed`),
             databases/migrations* (one read). No migration.
Done when:   A proven, B published, C published 5 minutes later, C crashes: the app goes back to A,
             not B, and the issue names A and says that B is skipped; B has a migration and ended
             migration_blocked, C has none and crashes: nothing switches (A is behind the
             migration); with no proven release nothing switches and an issue opens; a watch that
             passed with the setting off proves nothing; a rollback to a proven release is proven;
             the rate before is still read from the replaced deployment; a migration applied directly
             on a bound live database after the target's publish gives migration_blocked, also when
             the engine committed and its row is not written yet; a held migration lock is a failed
             try, not a release; T-248 (1) and (5) are done. Mutations: "the target is the last
             live release", "direct migrations are not read", "no migration lock". Kimi APPROVE.
After:       nothing. Effort M. s3/app-heal, s3/r-5, s3/rt-sec and s3/core-3 change
             the same store or deployment files: rebase after them.
```

```markdown
ID:          W-3p
Goal:        A pod that Kubernetes removed is not an app crash (W3C-F3).
May change:  crates/ruum-runtime/src/kube/pod.rs and its tests.
Done when:   a pod with deletionTimestamp, reason Evicted or the condition DisruptionTarget and a
             container that ended with ANY code reads as Killed; OOMKilled stays OutOfMemory; a pod
             without those marks and with exit 0, 1, 137 or 143 stays Completed. Mutation: "the
             container's end is read first".
After:       nothing. Effort S. If RUNTIME-2 is built first, it can take this over (same function).
```

```markdown
ID:          C-W3C
Goal:        The contract of section 6 (1 to 5) and the STEP3 text "Automatic rollback".
May change:  contracts/openapi.yaml, contracts/events/, contracts/mcp/tools.yaml, docs/STEP3.md, the
             generated files, crates/ruum-testkit/ (fixtures, permission rules, isolation cases).
Done when:   the change is additive; the test kit has isolation and permission cases for
             release_watch (null without `edit`). The texts of item 4 say what is true in the release
             that ships them: the new rules go in with W-3e and W-3f2, not before.
After:       the person's answers (section 8). Effort S.
```

```markdown
ID:          W-3s
Goal:        A suggestion: the mark, its issue, the event and `release_watch`. The watch goes on.
May change:  crates/ruum-core/src/apps/rollback.rs, apps/store/*, the App read, a migration.
Done when:   a watch with a mark still rolls back on a later signal, and then BOTH issues exist; a lost
             suggestion issue is opened on a later tick while the watch still watches; one suggestion
             per watch; the end of the window gives rollback_blocked with the reason `suggested`; the
             setting off gives no suggestion. Mutation: "one fingerprint for both issues".
             The first real user is W-3e; here a test sets the mark.
After:       C-W3C, W-3d. Effort M.
```

```markdown
ID:          W-3e
Goal:        The 5xx rule counts people who got a `5xx` from the app, and needs data from before
             (W3C-F4, F5, F8; the gateway half of RELIABILITY-6).
May change:  crates/ruum-gateway/src/metrics.rs, core_api.rs, crates/ruum-api/src/internal.rs,
             crates/ruum-core/src/apps/rollback.rs (evaluate_error_rate, the read of the bound
             databases before a release), apps/store/*, a migration.
Done when:   five partner keys or five agents never roll back; five people with `500` from the app do;
             five people who only get "crashed", "not running" or a timeout give a suggestion; with
             fewer than five people in the hour before, five people with errors give a suggestion and
             no release; a bound database that does not answer stops the release and the watch goes on; a
             report of an older gateway never reaches the floor. Mutations: "partner keys count as
             people", "gateway errors count as errors of the app". Kimi APPROVE.
             `gateway_502_counts_while_over_limit_503_never_triggers_rollback`
             (`ruum-gateway/tests/auto_rollback.rs`) holds today's rule: question 1 is the decision
             to change it. The other force and block tests pass unchanged.
After:       W-3s. Effort M.
```

```markdown
ID:          W-3f1
Goal:        The start check runs after a publish and records its result. It decides NOTHING yet.
May change:  crates/ruum-core/src/apps/rollback.rs, apps/rollback/check.rs (new), apps/sandboxes.rs
             (a claim that stays until healthy), apps/store/* (renew a slot claim), a migration.
Done when:   no visitor reaches the instance before `ok` (they get "starting"), and after `ok` the
             same instance serves; nothing starts beside a running live instance; a healthy live
             instance is `ok` without a start; an app without bindings gets no start after a publish;
             a full workspace, a runtime outage, a missing image, Killed, a supervisor failure and a
             wait that ends without a verdict are `unknown`; a check never makes a person's publish
             answer 429; a check that outlasts the tick, fails, panics or loses its server or a lease
             is counted once and leaves no instance. Mutations: "Killed is failed", "a timeout is
             failed", "the slot is given up at the start". Kimi APPROVE. On staging: one app of each
             kind, by hand; then read the results of one week.
After:       RUNTIME-2 (restart with back-off, and the supervisor's own failure as a separate end), W-3s.
             Effort M.
```

```markdown
ID:          W-3f2
Goal:        Two failed starts roll back. Crashes and failed health checks are only hints (K1, F6).
May change:  crates/ruum-core/src/apps/rollback.rs, apps/rollback/check.rs, apps/store/*.
Done when:   a release that fails only with its live bindings is rolled back with no visitor at all;
             one request that crashes a healthy release never rolls back, and three crashes give a
             suggestion, also when five colleagues meet the crash; the same for a request that blocks
             the health check; a crash at minute 1 does not stop a real start failure at minute 8
             from rolling back; an app that uses all 5 connections of its database role is never
             rolled back for it; a rollback whose target does not start switches once only; a watch
             without an `ok` ends as `not_checked` and proves nothing. Mutations: "one crash rolls
             back", "one failed start is proof". Kimi APPROVE.
             The tests that hold today's rule (`sandbox_crash_loop_rolls_back_and_opens_issue`,
             `sandbox_failed_health_checks_roll_back_while_healthy_or_stopped_do_not`) need a
             decision before they change (CLAUDE.md); question 1 is that decision.
After:       W-3e (else F8 opens), W-3f1 with results that look right. Effort M.
```

```markdown
ID:          U-W3C
Goal:        The person sees it: the APP-15 banner, the suggestion, the setting (W3C-F7).
May change:  web/src/pages/apps/, web/src/mocks/apps.ts, web/src/locales/{en,et}.json.
Done when:   from the Overview alone a person can say what happened, why, and which versions were
             skipped; "Go back" uses the normal rollback with the migration text; no button without the
             right; a person with manage can turn the setting off; browser tests for rolled back,
             suggested and blocked.
After:       C-W3C (mocks first), W-3s. Effort M.
```

If the capacity is not there: **W-3d alone removes the worst case** (going back to a broken release).
If W-3f is not wanted, set crash and health to "suggest" once RUNTIME-2, W-3s and W-3e are merged. That
is option C for those signals, with effort S.

## 8. Questions for the owner

1. **May one visitor's crash take a new version back?** Today it can.
   *Recommended: no.* Ruum starts the app again, out of reach of visitors, and goes back only if it
   does not start twice. Otherwise it tells you and offers a button. This replaces W3C-D2.
2. **Should Ruum go back without asking when it has proof?**
   *Recommended: yes, on by default, with a switch per app.* An app that cannot start at night should
   not wait for morning. You always get a message.
3. **For public apps, are errors of unknown visitors only a message to you?**
   *Recommended: yes.* Ruum cannot tell a real problem from someone who makes errors on purpose. If the
   app does not start any more, Ruum still goes back by itself.

The numbers in 4.7 need no answer now. They stay provisional until there is real traffic (with P-210).

## 9. What I did not read

- Kimi's raw transcripts of W-3c: only the start of round 1. For rounds 1, 2 and 7 I read the summary
  files; rounds 3 to 6 and 8 to 15 I know from the reviews, retros and backlog rows.
- `docs/STATUS.md`, `DESIGN.md`, `STEP2.md` and `STEP3.md`: only the parts of this area.
- The full code of the memory store, the Docker driver, `approvals.rs`, the database restore and the
  issue service. The rule for an in-place database restore (4.3) is new and was not checked against the restore code.
- `s3/app-heal`: the file list, its STEP3 text and part of the diff. Other open branches: file names.
- W3C-F3 was not reproduced. Before W-3d, drain one staging node with a throwaway app, or write the
  fake-API test first.

## 10. Critic

Read on the same checkout (`3ab39b5a`), 2026-12-22. Nothing was built, run or measured. The base holds:
W-3c is merged, F1, F2, F4, F5 and F6 are right in code, and option D is the right choice. The first text
of D had these faults. All are corrected above.

| # | Severity | Fault in the first text | Correction |
|---|---|---|---|
| C1 | High | **The start check could take back a good release.** It ran a second copy beside the live instance. A binding's role has 5 connections, so a healthy live instance can starve the copy; two such starts were "proof". | 4.2: the check is the live start itself, inside the sandbox slot. A healthy live instance is an `ok`. |
| C2 | High | **An outsider could still force a rollback.** It is F8. The threat table said "no release". | 4.1: P2 counts only `5xx` answers of the app itself. W-3f2 comes after W-3e. |
| C3 | High | **The check blocked the person's fix.** It held the only build slot (default 1) for minutes right after a bad publish; the fix got `429`. | 4.2: no build slot. |
| C4 | Medium | **`failed` was too wide.** `start_and_check` calls `Killed`, a supervisor failure and a slow runtime a failure of the app. The limit of 120 s also ended before the driver's verdict for long health timeouts. | 4.2, 4.7: only an app exit or `Unhealthy` is `failed`. |
| C5 | Medium | **"W-3d closes the gap" of direct migrations was wrong.** The row is written after the engine commit, so the release transaction cannot see a schema change in that gap. | 4.5: the migration lock, then the read. Unknown outcomes and in-place restores count too. |
| C6 | Medium | **The rollback's issue got lost after a suggestion**, because both had one fingerprint. | 4.4: two fingerprints, two columns. |
| C7 | Medium | **The rule "3 workspaces and half of all checks" was needless.** On a small platform it never fires, it let one tenant weaken others, and it broke the design's own lesson "no shared budget across tenants". | Removed. A read of the bound databases before a release covers the likely case. |
| C8 | Medium | **Needless schema:** a new state, a null in an old column, `proven_at`, a backfill, and a reader one release before the writer. | 4.3, 4.4, 6: proven is computed from rows that exist; the suggestion is a mark; first publishes get no watch. W-3d has no migration. |
| C9 | Medium | **The target was mixed up with the deployment before.** The error rate "before" and five issue texts read `previous_deployment_id`. | 4.3: two values. |
| C10 | Medium | **A test in W-3d was wrong.** After "B ended migration_blocked" it wanted a rollback to A, which crosses B's migration. | Card W-3d. |
| C11 | Medium | **In between, W-3e broke rule 7.** Before W-3f a suggestion ended the watch, so early errors of people disarmed the later proof. | New card W-3s, before W-3e. |
| C12 | Low | A pod under removal counted as killed only with 143 or 137. Many node apps exit with 0 or 1 on `SIGTERM`. | Card W-3p: any code. |
| C13 | Low | No end was given for a watch with only `unknown` results, and none for the check after a rollback, which has no watch. Agents were not named among the visitors. | 4.1, 4.4, 4.5. |
| C14 | Low | W-3f was too big (L), and W-3d mixed two crates with no link. | W-3f1 (records only) and W-3f2 (decides); W-3d and W-3p. |

### What stays open

1. **The slot as a waiting room (4.2) is the part to review first.** The claim, `replaces`, the abandoned start
   and the place under LIM-1 exist. Not there: a renewal of the slot claim, and a start by somebody else than
   the directory. The directory of each replica keeps a cache of its own; the builder must show that no
   replica serves the instance before the claim ends.
2. **RUNTIME-2 is not designed for this yet.** W-3f1 needs from it: an ended instance may be replaced, the
   back-off holds visitors but not the watcher, and the supervisor's own failure has its own end reason.
3. **An outage of `ruum.internal`** (or another shared service that an app needs at start) still looks like the
   app's fault, and P1 can fire. One wrong switch per app, with an issue. Accepted for now, with the alert.
4. **A person's error in the data** (not the schema) after the publish looks like a bad release to P2. Accepted.
5. **An app with bindings that hangs only under real traffic** gets a suggestion, not a rollback. This is the price
   of "visitors make no proof".
6. **K1 stays on `main` until W-3f2.** If RUNTIME-2 is late, the person should at least confirm W3C-D2.
7. The warm instance after a publish uses one of 4 sandbox places for up to 15 minutes. Measure it in W-3f1.
8. How Ruum reads "once from every bound database" was not looked up; the engine may need one small call.

### What the critic did not read

The Kimi transcripts and reviews of W-3c; `docs/STATUS.md` in full; `STEP2.md`; the memory store; the restore
code; the web UI; the diffs of the open branches (only the file list of `s3/app-heal`). F7 and the statement on the
number of Kimi rounds were not checked again. All of `rollback.rs` was read except its tests; of
`deployments.rs`, `sandboxes.rs`, `node22.rs`, `metrics.rs` and `migrations.rs` only the parts named here.
