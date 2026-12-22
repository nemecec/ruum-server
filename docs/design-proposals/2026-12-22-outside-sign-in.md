# Design: signing in to services outside Ruum with a Ruum account

> **Status: proposal of 2026-12-22, not decided and not built, except where a decision record says so.** The points in "Draft decision record", "Decided by the person", are decision 0012; the rest is open.
> `docs/DESIGN.md` and `docs/STEP3.md` win where they differ. Card IDs are placeholders and numbers are first guesses.
> "Panel" files are the working files of the agents and are not in this repository. The steps that show how an
> open security fault can be used were left out here; they are in the panel copy.

Date 2026-12-22. Read on `origin/main` = `3ab39b5a`. No code was written, built, run or measured.
Source: item 6 of the panel's backlog draft of 2026-12-22, with the owner's decisions and the confirmed proposals. They are not reopened here.
Every number is **provisional**: a first guess, unless the text says that the owner confirmed it.
A critic corrected this file on the same day. Section 14 lists the changes and what stays open.

## 0. The answer in short

| Question | Choice |
|---|---|
| Who is the provider | **Ruum's core**, with a small OpenID Connect provider of its own. Zitadel stays behind it and only signs the person in |
| Address | A separate issuer: `https://ruum.space/v1/signin`, with its own discovery document, endpoints and keys. The OAuth server for agents does not change |
| What the service gets | An ID token for that service only: a random subject, a random space ID, the roles; name and e-mail only at the approved level |
| Who decides | A person applies, a platform admin approves one fixed version, a space admin enables that version for the space |
| Recheck | The standard refresh token grant. Each refresh reads the live rights and returns a new ID token, or `invalid_grant` |
| Events | Signed security event tokens, pushed to one callback address, with retries |
| Deleted account | An event that the service must confirm. Unconfirmed ones show to the platform admin |
| Rights | Rows in Postgres, managed by space admins only. **Not** a node in the tree (section 2.2) |
| Default | Off on every instance until a server setting turns it on |

Two things on main block parts of this work:

- **No code deletes an account.** `users.deleted_at` is read in many places and set only by tests (backlog T-170). The "account deleted"
  event has nothing to start it until an account deletion card exists.
- **The stored e-mail can be out of date** (`panel/deep1/auth.md` AUTH-1). A service at the e-mail level could then get an address that
  now belongs to somebody else. AUTH-1 must be fixed before any service is approved at that level.

## 1. The problem

A service that does not run on Ruum (one has asked) wants its users to sign in with their Ruum account, and wants the
space to decide who gets in and with which role. Today this is not possible:

- The OAuth server serves agents only. `resource_audience` (`crates/ruum-core/src/agents/oauth.rs:345`) refuses every resource except
  the API origin and `/mcp`, and the consent makes or binds an agent.
- Its clients register themselves, without review (`POST /v1/oauth/register`), and are public clients without a secret.
- The metadata (`crates/ruum-api/src/routes/system.rs`) has no OpenID scope, ID token or userinfo endpoint.
- The `Ruum-User` token has the right facts, but only apps behind the gateway get it, for 60 seconds at a time.

What the design must fit:

| Fact | Where | Effect here |
|---|---|---|
| All API tokens are signed with one Ed25519 key, published at `/.well-known/jwks.json` | `identity/tokens.rs` | ID tokens need another key and issuer |
| OpenID Connect Discovery says that RS256 must be supported | OpenID Connect Discovery 1.0 | A new RSA key; EdDSA alone is not enough |
| A sign-in for an app already runs as a one-time code bound to person, session and target | `identity/app_sign_in.rs`, `routes/auth.rs` `app_login` | The same pattern for services |
| Every table has `tenant_id`; no query joins two tenants | `CLAUDE.md` | An application belongs to the operator's space, an enabling to the other space |
| A member of a team space manages the whole team tree by default | `contracts/authz/schema.zed`, `team_manager` | A node would let every member manage a service |
| The edge sends `/v1/*` and `/.well-known/*` to the server, other paths to the web UI | `deploy/dev/caddy/Caddyfile:17`, `deploy/staging/charts/ruum/templates/_caddyfile.tpl:60` | An issuer under `/v1/` needs no edge change |
| Platform admins are listed identities, with a sign-in at most 60 minutes old for a change | `crates/ruum-core/src/admin.rs` | The review uses the same check |

## 2. Options and costs

Costs are in cards (S, M, L), not time.

### 2.1 Who is the provider

| Option | For | Against | Cost |
|---|---|---|---|
| **A. A provider in the core** | Spaces, roles, pseudonyms and revocation come from Ruum's own data. Standard for the service | A security-sensitive surface that Ruum owns | about 14 cards (section 11) |
| B. Register services in Zitadel | A mature provider, little code | Services would get Zitadel's subject, the same for all of them, unless each is set up otherwise. It knows no Ruum space, role, enabling or data level. Rights would have to be copied into Zitadel and kept equal | M at first, then a permanent sync |
| C. A small sign-in app on Ruum that hands over a signed confirmation | Works today | An own protocol for each service, no recheck, no standard library | S per service, and it does not end |
| D. Extend the agent OAuth server | Reuses the endpoints | Mixes self-registered public clients with reviewed ones, and tokens that open the API with tokens that must not. One mistake in an `aud` check becomes API access | M, high risk |

**Choice: A.** B cannot answer "may this person use this service in this space" without a copy of Ruum's rights. C is what item 6 wants to
leave behind. D saves little and removes the best protection, which is that the two token kinds share no key, issuer or endpoint.

This keeps design 4.2 ("Do not write the identity provider yourself"): passwords, passkeys, Google and Microsoft stay in Zitadel. Ruum
only states facts that it owns, as it already does for apps and agents.

### 2.2 Where the rights live

| Option | For | Against |
|---|---|---|
| A node of a new type in the space's tree | The share dialog, app roles and trash exist | Every team member has `manage` by default, so any member could give roles, move or trash the service. The owner decided that the space **admin** enables it. Step 1 rights only add, so a node cannot be locked. Copy, links, share links and agent scopes would each need a refusal |
| New definitions in SpiceDB | One engine; groups later | Tuples, outbox and rebuild for a flat list |
| **Rows in Postgres behind one function** | Admin-only by construction. The check and the token are in one transaction, so there is no stale answer | A small access screen of its own. Groups need a change later |

**Choice: rows.** `outside::access(tenant, service, user) -> Option<Roles>` is the only place that answers the question. When groups
arrive, that function asks the engine and nothing else changes. This departs from backlog item 6 (a), which said "perhaps as a node".

### 2.3 How the service rechecks

| Option | For | Against |
|---|---|---|
| **Refresh token grant** | Every OpenID library has it. `expires_in` carries the recheck interval, so a library does it by itself | The service stores one secret per person |
| Token introspection (RFC 7662) | Simple | The service has to build the timer; fewer client libraries |
| A list of people with access | One call for all | Shows the service people who never signed in |

**Choice: refresh.** The refresh token does not rotate. It works only together with the service's own credential, which RFC 9700 accepts
for confidential clients. Rotation would log people out when two servers of the service refresh at once.

### 2.4 Events

**Choice:** single signed events over HTTP push (RFC 8417, RFC 8935) with the OpenID RISC and CAEP event types. Ruum does **not** offer the
stream management API of the Shared Signals Framework, and the capabilities page says so. There is one callback address per service, set
in the application. OpenID Back-Channel Logout would be a second channel for one of the four events, so it is left out.

## 3. Words

| Word | Meaning |
|---|---|
| Outside service | A reviewed service that does not run on Ruum. In the code: `outside_service` |
| Operator | The space that applied for the service and answers for it |
| Version | One application, fixed when it is sent. A change is a new version |
| Enabling | One space that turned one service on |
| Connection | One person in one space at one service. It holds the subject that the service sees |

**Labels.** "Sign in with Ruum" stays on the page of an app **on** Ruum (`docs/ux/apps/copy.md:380`). The button on an outside service is
**"Continue with Ruum"**. The federation option keeps "Sign in with another Ruum". Ruum's own screens say "Outside services".

## 4. Exact behaviour

### 4.1 Application and review

An admin or owner of any space applies for that space. People only, with the web session; never an agent.

The application holds: name, logo, website, privacy page, contact, country where the data is kept, redirect addresses (1 to 10), callback
address, level with **a reason for each detail**, roles (key and description, as in an app manifest), recheck interval, and the accepted
version of the terms. The terms carry the duties: delete on request and confirm it, recheck in time, never use e-mail as the account key,
pass no data on.

Addresses are `https` only and match exactly. There are no wildcards and no loopback addresses; a development instance of Ruum serves
local tests. The operator proves each host with a DNS TXT record, using the check of custom domains (`apps/domains.rs`). A host that is
not proven cannot be sent for review.

| State of a version | Meaning | Next |
|---|---|---|
| `draft` | Being written | `submitted` |
| `submitted` | Waits for a platform admin; nobody can change it | `approved`, `refused`, `withdrawn` |
| `approved` | The newest one that may be used | `replaced` |
| `refused` | With a reason that the operator sees | a new version |
| `replaced` | A newer one is approved. Spaces that enabled this one still use its details and interval | none |
| `withdrawn` | History | none |

| State of a service | Sign-in | Recheck | Events |
|---|---|---|---|
| `new` (no approved version) | no | no | only the test event |
| `active` | yes | yes | all |
| `suspended` (platform admin, at once, with a reason) | no | refused | access removed and account deleted only |
| `closed` (by operator or platform admin, final) | no | refused | as suspended |

- The admin sees the previous approved version side by side, and approves the **hash** of what the page showed. If another version was
  sent in between, the answer is `409 conflict`.
- An approval needs a platform admin's sign-in at most 60 minutes old, and a reason. Approval and refusal are mailed to the contact.
- When the platform admin belongs to the operator's space, the approval is allowed and the audit entry says so. With one admin there is
  no second person (ADMIN-5). This will be the case for the first service.
- A suspended or closed service can still confirm deletions (4.9). So its secret keeps working for that one call. A stolen secret is
  ended by itself, not by a suspension.
- The host proof is checked when the version is sent and again at the approval. Later it is not checked. If the domain gets a new holder,
  codes that arrive there are useless without the client secret, but events (a subject and a type) reach the new holder.
- The client secret (`ruum_os_secret_...`) is shown once, after the approval. Two can be live at once, so that it can be changed without
  a stop. Only the hash is stored.

**What a new version does to spaces that use the service:**

| Change | Effect |
|---|---|
| More details, or a longer recheck interval | The space stays on its old version until an admin enables the new one. The old level is still served |
| Another country | Not settled (section 14, open point 8): Ruum cannot keep a space's data in the old country by itself |
| Name, logo, addresses, new roles, fewer details, shorter recheck | At once. Every space gets an audit entry |
| A role removed | Its grants stay but give nothing, as for apps (design 9.3) |

One function calculates what applies, from the newest approved version and the version that the space enabled:

- addresses, name, logo and the list of roles: the newest approved version;
- details: only those that are in **both** versions;
- recheck interval: the smallest of both versions and the space's own value.

So a version that both adds a detail and changes an address needs no special case. A service cannot move to another operator: its row is in the
operator's space. The new operator applies for a new service.

### 4.2 Enabling in a space

Only an admin or owner of the space, with the web session. `x-ruum-user-only` is not enough for this, because it also accepts a user
token (`contracts/openapi.yaml`, "Users only"). The operation checks that the request has a session, as `admin.rs` does. The request names the version that
the page showed; if a newer one was approved in between, or the service was suspended, the answer is `409 conflict`.

The page shows: who runs the service, where data is kept, each detail with its
reason, how often access is checked, and that Ruum cannot force the service to delete data. The admin then chooses:

- **who may use it**: "Everyone in this space" (members, never guests) or "Only people I choose" (people of the space, also guests).
  Nothing is preselected;
- roles for people, and one role for everyone else who has access, or none;
- optionally a shorter recheck.

The admin's confirmation is the agreement to the data that leaves Ruum. The row keeps the admin, the time and the version.
In a personal space the person is the admin, so the same page is their own agreement.

When a person leaves the space, their row in the list of chosen people is deleted in the same transaction, as their app roles are
(`remove_member`, backlog S-43). Otherwise a later invitation would silently give the access back.

Disabling ends every connection of the space at once and sends "access removed" for each. The connections are kept, so that enabling the
service again gives people their old account, and so that a later account deletion still reaches the service.

### 4.3 Signing in

`GET /v1/signin/authorize` with `response_type=code`, `client_id`, `redirect_uri`, `scope` (with `openid`), `state`, PKCE `S256`, and
optionally `nonce`, `prompt`, `max_age`.

1. Ruum checks the client and the exact redirect address first. If one is wrong, or the service is not `active`, the person sees an error
   **page on Ruum** and is never sent on. All later errors go to the redirect address, which a platform admin has reviewed.
2. The request is kept in a sealed cookie of its own for 10 minutes (`ruum_signin_<hash>`, `HttpOnly`, `SameSite=Lax`, path `/v1/signin`, at most 3
   at once; the oldest goes first). Without a Ruum session, the normal sign-in runs, and its `return_to` holds only the short hash. The request must
   **not** be sealed inside `return_to`: that is encoded twice, and with the limits of section 5 the sign-in cookie would have about 4,135 bytes
   today, above the 4,096 of the browsers. The cookie of its own has at most about 3,100 bytes (calculated, not measured).
3. Ruum finds the spaces of the person where the service is enabled **and** the person has access.
   - None: "You don't have access to *service*. Ask an admin of your space." The person's own space is offered with "Turn it on for
     my own space", which opens the page of 4.2.
   - One: go on. Several: the person chooses, each time. The space of the newest grant is preselected.
4. First sign-in of a connection, or the details changed since the last notice: **the notice**. It says what goes where, why, and who
   enabled it. The actions are "Continue to *service*" and "Go back". It is information, not consent; the row keeps when it was shown.
5. In one transaction: lock the session, user, membership and enabling rows `for share`, in this order; check access again; make or reuse the
   connection; store a one-time code. Then go to the redirect address with `code`, `state` and `iss`. Without the locks, a removal that commits at the same
   moment finds no connection yet, and no event is ever made for it. The answer has `Cache-Control: no-store` (otherwise the idempotency table
   keeps the code, as in AUTH-8) and `Referrer-Policy: no-referrer`.
6. `POST /v1/signin/token` with the client secret (HTTP Basic), the code and the PKCE verifier. The answer has an ID token, an access
   token, a refresh token and `expires_in` = the recheck interval in seconds.

A code works once, for 60 seconds, for that client, address and verifier. The exchange takes the same locks and checks again: the session has
not ended, the service is active, the person has access. A second use, by the same client with its secret, ends the grant that the first use made.

`prompt=none` answers `login_required` or `interaction_required` and shows nothing. `prompt=login` and a `max_age` that has passed ask
Zitadel for a fresh sign-in. `prompt=none` with several spaces answers `interaction_required`. `prompt=select_account` works as `login`.

The start of the Ruum session is **not** proof of a fresh sign-in: Zitadel can finish from its own session without a question (ADMIN-4), and the
person can remove `prompt` from the address. So Ruum must read `auth_time` in Zitadel's ID token (`IdClaims` in `identity/oidc.rs` does not read it today),
keep it on the session, and compare it with the time in the request cookie. That comparison also stops an endless loop after the sign-in. If
`auth_time` is missing or too old, the service gets `login_required`. This is card SI-4b, and it also closes a part of ADMIN-4.

### 4.4 Data levels and claims

| Level | Scopes that work | Claims |
|---|---|---|
| 1 (default) | `openid` | `sub`, `space`, `roles` |
| 2 | and `profile` | and `name` |
| 3 | and `email` | and `email`, `email_verified: true` |

- The token holds only what the request asks for **and** the enabled version allows. The rest is left out, never an error, as for app
  manifests. An address that is not verified is left out.
- **`sub` belongs to one connection**: this service, this space, this person. It is 128 random bits, stored, not calculated. A
  calculated value could be made again after a deletion; a random one is gone with its row.
- `sid` is the random ID of the **grant**, never the ID of the Ruum session. The session ID would be the same at every service, so two services
  could join their users with it.
- `auth_time` is sent only when the request has `max_age`, as the standard asks. To the second, it is nearly the same kind of link between two services.
- An ID token from a refresh has the same `iss`, `sub`, `aud` and `sid`, a new `iat`, and no `nonce` (OpenID Connect Core 12.2).
- `space` is a random ID for this service and space, so the service can group people. The space's **name** is not sent, because the name of
  a personal space holds the person's name.

ID token example (header `alg: RS256`, `typ: JWT`, `kid`):

```json
{ "iss": "https://ruum.space/v1/signin", "aud": "ruum_os_client_...", "typ": "outside_id",
  "sub": "os_5hJ...", "space": "osp_9kQ...", "roles": ["editor"],
  "sid": "osg_7tR...", "nonce": "...", "iat": 1798000100, "exp": 1798000400 }
```

### 4.5 Tokens, kept apart from agent and API tokens

| Token | Form | Opens | Life |
|---|---|---|---|
| ID token | JWT, RS256, own key set `/v1/signin/jwks.json` | nothing; it only states facts | 5 minutes |
| Access token | opaque, `ruum_os_at_...`, stored as a hash | `GET /v1/signin/userinfo` only, which reads the live rights at each call | the recheck interval, or until the grant ends |
| Refresh token | opaque, `ruum_os_rt_...`, stored as a hash | the token endpoint, with the client secret | until the grant ends |
| Event | JWT, header `typ: secevent+jwt`, no `exp`, no `sub` | nothing | none |

Five separations hold at the same time: other key, other issuer, other audience, other `typ`, other endpoint. The API verifies only its own
Ed25519 key and issuer, so an ID token fails there even if one check were forgotten. The opaque tokens are not JWTs. The new prefixes
join `SECRET_PREFIXES` (`identity/idempotency.rs:42`).

The RSA key comes from a file (`RUUM_SIGNIN_KEY_FILE`), as the gateway's key does. The key set can hold two public keys, so that the key can
be changed: publish the new one, wait a day, then sign with it.

### 4.6 Discovery and the capabilities page

- The issuer can never change after the first real service: services store `iss` with `sub`, and another issuer means other accounts.
- `GET /v1/signin/.well-known/openid-configuration`: the standard document for an issuer with a path. It says
  `authorization_response_iss_parameter_supported: true` and `request_uri_parameter_supported: false` (when it is left out, it means true). It lists only what works:
  `code`, `authorization_code` and `refresh_token`, `S256`, `client_secret_basic`, `subject_types_supported: ["pairwise"]`, `RS256`, the scopes and claims.
- `authorize` accepts `GET` only. The standard also asks for `POST`, but the browser sends no `SameSite=Lax` cookie with a `POST` from another site.
  The capabilities page names this deviation.
- **No document at the root** `/.well-known/openid-configuration`. Clients of the agent OAuth server may look there, and they would find
  endpoints that refuse them.
- A public page, "Continue with Ruum: what it offers", for developers: levels, claims, events with examples, recheck, duties,
  how to apply. Its tables are generated from the same constants as the discovery document, so that they cannot differ.

### 4.7 Recheck

The service calls the token endpoint with `grant_type=refresh_token`. Ruum reads the rights then, without a cache:

| Situation | Answer |
|---|---|
| Access holds | A new access token, a new ID token with the current roles and details, `expires_in` |
| Access lost, connection ended, person signed out, account deleted | `400 invalid_grant` |
| Service suspended or closed, wrong secret | `401 invalid_client` |
| Too many calls | `429` with `Retry-After`. The service handles it as a fault, never as lost access |
| Ruum has a fault | `503`. The service keeps the person signed in for at most one more interval, then ends the session |

So a removal without an event takes effect within one interval, or within two when Ruum has a fault at that time.

The interval is calculated as in 4.1. The owner confirmed: default 1 hour, 5 minutes to 24 hours.
The duty in the terms is: **before the service serves a person, the last check is not older than the interval.** It does not have to check people who
are away. So one late connection proves nothing, and a warning for it would show all the time. Ruum warns the space admin and the platform admin
only when a service has grants older than 7 days and refreshed none of them in 7 days. "Last check" is shown per service and by day,
not as a log of a person's use.

A grant ends 90 days after the last full sign-in. When the Ruum session still lives, the new sign-in needs no click (with several spaces, one).
A connection has at most 20 live grants, one for each browser or device; the oldest ends when there are more.

### 4.8 Events

| What happened | Event type | Content |
|---|---|---|
| Access removed (person, role list, space or service) | RISC `account-disabled` | none; no reason is given to the service |
| Access given back | RISC `account-enabled` | none |
| Roles changed | CAEP `token-claims-change` | `claims: { "roles": [...] }` |
| Signed out of Ruum | CAEP `session-revoked` | the `sid` of each grant that ended |
| Account deleted | RISC `account-purged` | the `deletion_id` for the confirmation |

The subject is `sub_id` with the format `iss_sub`. Names and e-mail addresses are never in an event.

**How changes are found.** Ruum does not try to catch each cause. A trigger on `memberships` (only when the space has an enabling), and each write to the
access rows, puts the person into a small job table (the pattern of `telemetry_erasure_jobs`, migration 0031). A change of a whole service or space puts one job for
all, which the worker walks in pages. The worker calculates the access again and compares it with what the service was **last told**. A daily sweep over
all connections that are not deleted finds what a missed job left. (Not only live ones: a removal ends the grants, and its event may still be missing.)

Sign-outs and account deletions are not differences in access. Their events are written directly, in the transaction that ends the grants.

**What "last told" means.** This rule stops a service from staying on a wrong state:

1. The worker makes at most one unsent event for access and one for roles per connection. Before its first try, a new calculation may change or drop it.
2. From the first try on, its content and `jti` are fixed. The service may have received it even if Ruum saw no `202`.
3. Only a `202` moves "last told". After a try without a `202`, "last told" is **unknown**, and unknown differs from every state. So when access comes back after
   such a try, the service still gets `account-enabled`.

**Delivery** is a queue with a due time and a **lease**, not the method of the mail outbox. That worker (`mailing/outbox.rs`) keeps its transaction and row lock open
while it sends. Here, slow callbacks would hold the database connections of the whole server. So: claim rows and commit, send, then write the result in
a second transaction if the lease is still ours. The worker is woken after the commit of the change.

- `POST` with `Content-Type: application/secevent+jwt`. Only `202` counts as received. The `jti` is the same for each try.
- One event at a time per connection, in order. An account deletion drops the unsent events before it, so that nothing can hold it back.
- `iat` is the time of the calculation, in whole seconds. An event and a refresh can cross. So the page tells services: take `account-disabled` and `session-revoked` at
  once; for every other event, refresh and use that answer.
- **Failures are counted per service, not per event.** After 5 failures in a row the service is "silent": Ruum sends one event as a probe after 1, 5 and
  30 minutes, then each hour. The first `202` starts all the others again. With a timer for each event, 10,000 waiting events with 10 seconds each and 5 at once
  would need more than 5 hours per round.
- An access, role or sign-out event ends after 7 days. "Last told" stays unknown, and the state is sent again when the service answers a probe.
  Deletion events are tried until they are overdue (4.9), then only with "Send again".
- The worker connects only to public addresses: it resolves the name, checks each address with `ruum_egress::addr` (`canonical`, then `is_public`) and a deny list,
  and connects to the checked address, port 443 only. No redirects, no environment proxy, 10 seconds, 4 KB of answer read. **This check is the only guard**: no
  network policy limits what `ruum-server` can reach on staging, and the server has no deny list today (`EGRESS_DENY` belongs to the egress proxy). The server needs the
  same list as a setting, and must not start with the feature on and the list empty, except in development.
- 24 hours of failures: a mail to the contact, and "Callback does not answer" for the platform admin and the space admins.

The operator can send a test event (the verification event of the Shared Signals Framework). A `202` to it is required before an application can be sent. The
host proof comes first, because any person with a space can write an application and would otherwise make Ruum call an address of somebody else. At most 10 test events an hour per service.

**Sign-out.** An explicit sign-out of Ruum, or ending that session in the account settings, ends the grants and unused codes of that session, in the
transaction of `end_session`. The grants can be in several spaces, so this is a write by session ID in system mode, as `app_session` reads. A session that
only runs out does not end them, because the service must be able to recheck while the person is away. The grant keeps the session ID without a foreign key: the
sweeper deletes old sessions after 7 days (`identity/sweep.rs`). After that, the person ends the grant with "Sign out of this service".

### 4.9 Deleted accounts

1. The account deletion sets `users.deleted_at`. From that commit on, `outside::access` answers no, so each refresh fails at once. A trigger makes a job. The worker
   finds the connections by `user_id` in system mode (an index), then works in one transaction per space. It needs no walk over all spaces.
2. For **every** connection of the person, also ended ones and ones of a disabled or suspended service, the grant ends, `user_id` becomes null,
   and an "account deleted" event is written.
3. The service answers `202` (received), deletes, and then calls `POST /v1/signin/deletions/{deletion_id}/confirm` with its client secret.
   `202` alone is not a confirmation. This call is Ruum's own, because no standard has one. It may be repeated, also after "overdue", and it works
   for a suspended or closed service.

| State | When | Who sees it |
|---|---|---|
| `sent` | Written, maybe not yet received | nobody |
| `received` | `202` | nobody |
| `confirmed` | The call of step 3 | the platform admin's list, 30 days; then the `sub` is removed and a record without a person stays |
| `overdue` | 30 days without a confirmation | the platform admin, with the contact and "Send again" |

Leaving a space is **not** a deletion. The service gets "access removed", and the data stays there under the space's agreement with the service. The notice and
the account page show the service's contact and privacy page, so that the person can ask there.

No code deletes a space today. The card that adds it must do two things: refuse while the space operates a service that is not closed, and send "account
deleted" for every connection of the space before the rows go.

The account deletion card must keep a personal space's row until its deletion events are confirmed or overdue, and must run in the home
tenant's context or in system mode (T-170).

### 4.10 What each person sees

- **Person**, account page: each outside service, the space, what is sent, who enabled it, "Sign out of this service".
- **Space admin**, space settings: the services that are on, people and roles, a waiting new version, last check, callback state, "Turn off".
- **Platform admin**, console: applications to review, services with "Suspend", overdue deletions, silent callbacks.
- **Operator**: application, versions, secrets, test event, delivery failures by count. Never which spaces or people use the service.

Audit entries in the enabling space: `outside.enabled`, `outside.version_enabled`, `outside.disabled`, `outside.access_changed`,
`outside.first_sign_in` (the moment when data first leaves), `outside.deletion_confirmed`, `platform.outside_service_suspended`. Later sign-ins
and rechecks are not audited: that would be a record of when people work. In the operator's space: `outside.applied`,
`platform.outside_service_decided`, `outside.secret_made`. A guest's `outside.first_sign_in` is written too: it records data leaving under the space's agreement. This
is not the sign-in to Ruum that a host must not see for a guest (decision 0003-4).

### 4.11 Tables

Expand-only migrations, one per card that needs tables, so that no table is on main before its code. `0046` is the last on main, and open branches already use
`0047` to `0052`, so the integrator gives the numbers.
All tables have `tenant_id` first and forced row-level security.

| Table | `tenant_id` is | Main columns |
|---|---|---|
| `outside_services` | the operator | id, client_id, state, newest approved version, callback state (failures in a row, next probe) |
| `outside_service_hosts` | the operator | service, host, hash of the TXT value, proved at |
| `outside_service_versions` | the operator | id, service, number, content, hash, state, decided by, reason |
| `outside_service_secrets` | the operator | service, hash, made, ended |
| `outside_enablings` | the enabling space | service, version, space ID for the service, audience, default role, recheck, by, at, ended |
| `outside_access` | the enabling space | service, person, roles |
| `outside_connections` | the enabling space | id, service, user (null after deletion; unique with service while set), `sub`, notice, last told access and roles (or unknown), last check |
| `outside_grants` | the enabling space | `sid`, connection, platform session (no foreign key), token hashes, made, ends, ended |
| `outside_codes` | the enabling space | code hash, connection, platform session, details asked for, redirect, PKCE challenge, nonce, expiry, used |
| `outside_events` | the enabling space | connection, type, `jti`, content, made, first try, tries, next try, lease, received; for a deletion: `deletion_id`, confirmed |
| `outside_jobs` | the enabling space (the home space for a deleted account) | person, or all of a service; page mark |

Some reads and writes cross spaces. Each is one named function in system mode, returns only the fields that its caller needs, and joins no two tenants:

| Function | Gives |
|---|---|
| client ID, or service ID and version number | The service's state, the newest approved version, the enabled version |
| code or token hash (unique index over all spaces) | `(tenant_id, id)` |
| person | The spaces of the person; each is then checked in its own tenant context |
| person | Their connections, for the account page and the deletion |
| platform session | Ends grants and codes at sign-out |
| service | Counts for the operator, and lists without people for the platform admin |
| due events and jobs | The two workers |

## 5. Limits (provisional; none measured)

| Limit | Value |
|---|---|
| Services per operator space; versions in review per service | 5; 1 |
| Redirect addresses; roles; live secrets | 10; 20; 2 |
| `state`; `nonce`; a redirect address | 512; 128; 500 characters |
| Sealed request; code; ID token | 10 minutes; 60 seconds; 5 minutes |
| Token endpoint, per service, counted only after the secret was right | 6,000 a minute |
| Failed client secrets, per IP (a right secret always passes) | 30 a minute |
| Live grants per connection | 20 |
| Test events per service | 10 an hour |
| `authorize`, per IP | 60 a minute |
| Events in flight per service | 5 |
| Grant without a full sign-in | 90 days |
| Deletion becomes overdue | 30 days |
| Sweep over all connections that are not deleted | once a day |

Load estimate, not a measurement: 10,000 live connections with an hourly recheck are about 3 calls a second. With the shortest allowed interval of 5 minutes
they are 2,000 calls a minute. The first draft allowed 600, so a normal service would have been refused. The client ID is public, so a count before the secret
check would let anybody use up a service's limit. The limiter of `limits.rs` counts per process, per IP and only for `POST` with a fixed path; the limits here need an
extension (per service, and `GET` for `authorize`). AUTH-10 is in the same file.

## 6. Threat model

| Threat | Answer | What is left |
|---|---|---|
| A fake service copies a known name | Review by a person, DNS proof of each host, the operator and host on the notice | A mistake by the reviewer |
| A service changes after its approval | Fixed versions bound to a hash; addresses are part of the version; suspend at once | What the service does inside, which Ruum cannot see |
| An ID token is used at Ruum's API, MCP or an app | The five separations of 4.5 | none known |
| A token for one service is used at another | `aud` is one client; the terms and the page say to check it | A service that does not check |
| A stolen refresh token | Useless without the client secret | Theft of both: works until the secret or the grant ends |
| A stolen client secret | No access without a code or a refresh token of a person; two secrets allow a quick change; suspend | As above |
| Code theft, cross-site sign-in, mix-up of providers | PKCE, exact address, `state`, `nonce`, `iss` in the answer | A service that ignores `state` |
| Open redirect through `authorize` | Unknown or inactive service: a page on Ruum, never a redirect | none known |
| Clickjacking of the notice or the enabling page | `frame-ancestors 'none'`; changes need the CSRF header | none known |
| A stolen Ruum session opens outside services too | The session list, sign-out ends grants, `prompt=login` for sensitive services | Until the person or admin notices (see AUTH-6: a copied session has no last day) |
| Two services compare their users | `sub`, `space` and `sid` are random per service; no session ID; `auth_time` only on request. At level 2 the name helps, at level 3 the e-mail joins them | Events of one removal or sign-out reach both at the same moment, so services that work together can guess |
| Account takeover at the service through e-mail | Only verified addresses; the page says: use `iss` and `sub` as the key. AUTH-1 first | A service that uses e-mail as the key |
| The callback is used to reach inside the platform (SSRF) | Host proof first, public addresses only, deny list, port 443, checked address is the connected address, no redirects | The code is the only guard, because the server has no outgoing network policy |
| A slow or dead callback stops other work | Lease instead of an open transaction, failures per service, 5 at once per service | none known |
| Somebody uses up a service's rate limit | Counted only after a right secret | none known |
| Forged events | Signed with the sign-in key; `aud`, `iss`, `typ` | A service that does not check |
| A lost event, or one that arrived without Ruum knowing | The recheck; "last told" unknown after a try; the daily sweep | One recheck interval, two when Ruum has a fault, if the service rechecks |
| A removal at the same moment as a sign-in | Row locks at the code and at the exchange | none known |
| The database is restored from a backup | The runbook ends **all** grants (a restore brings ended ones back to life), sets "last told" to unknown, and runs the sweep | Connections made after the backup point are gone, so those people get a new `sub` and a new account at the service |
| A service ignores removals or deletions | "Last check", overdue list, terms, suspend | **Ruum cannot delete data outside Ruum.** The enabling page says so |
| An agent enables, applies or signs in for a person | The request must have a web session (checked in the code, `x-ruum-user-only` alone also takes user tokens), no MCP tool | An agent that controls the person's own browser |
| One space learns about another | Row-level security, narrow lookups, `space` is random per service | The operator can see that two connections have the same e-mail (level 3) |
| Ruum records when employees work | No audit of later sign-ins, times by day | The service has its own logs |

## 7. How it relates to other sign-ins

| | Continue with Ruum (this design) | Sign in with another Ruum (design 7.5) | Zitadel |
|---|---|---|---|
| Who asks | A reviewed service | Another Ruum instance | Ruum itself |
| What it gives | Access in one space, with roles | An account: "this is the same person" | A signed-in person |
| Who allows it | Platform admin and space admin | The other instance and the person (decision 40) | The operator of the instance |
| Provider | Ruum's core, issuer `/v1/signin` | Zitadel of the home instance, as design 7.5 says | itself |
| Subject | Random per service and space | One per person for that instance | Zitadel's user ID |

- The chain is: Google, Microsoft or a passkey, then Zitadel, then Ruum's account and session, then the ID token for the service. A
  service never talks to Zitadel and never sees its subject.
- Decision for now: **7.5 stays on Zitadel.** The new provider does not fit it, because 7.5 needs an account, not a role in a space, and
  personal accounts may turn federation on without a platform admin.
- The issuers differ, so both can exist at once. If the federation work later wants to hide Zitadel's subject, it can add a client kind to this
  provider. Nothing here blocks that.
- Self-hosted instances get this feature too. Each has its own issuer, services and admins; an approval on one means nothing on another.

## 8. Contract changes (one contract card)

- `contracts/openapi.yaml`, tag `outside`, all marked planned at first:
  - protocol: `outsideDiscovery`, `outsideJwks`, `outsideAuthorize`, `outsideToken`, `outsideUserinfo`, `confirmOutsideDeletion`. These use the OAuth error body, which
    `contracts/README.md` allows only for named endpoints today, so its sentence grows;
  - sign-in page: `getOutsideSignIn`, `continueOutsideSignIn`;
  - operator: `createOutsideService`, `listMyOutsideServices`, `getOutsideService`, `saveOutsideServiceDraft`, `checkOutsideServiceHost`, `submitOutsideService`, `withdrawOutsideService`,
    `createOutsideServiceSecret`, `endOutsideServiceSecret`, `sendOutsideTestEvent`, `closeOutsideService`;
  - space: `listOutsideServices`, `enableOutsideService`, `updateOutsideEnabling`, `disableOutsideService`, `setOutsideAccess`;
  - person: `listMyOutsideConnections`, `endMyOutsideConnection`.
- `enableOutsideService` takes the version that the page showed and has a `409`.
- Every operation with a person is `x-ruum-user-only`, and its text says that it needs a web session. All are `not_exposed` in `contracts/mcp/tools.yaml`.
- `contracts/admin/openapi.yaml`: `listAdminOutsideServices`, `getAdminOutsideVersion`, `decideAdminOutsideVersion`, `setAdminOutsideServiceState`,
  `listAdminOutsideDeletions`, `resendAdminOutsideDeletion`.
- New folder `contracts/outside/`: `id-token.schema.json`, `event.schema.json` with examples, and a README for developers.
- Texts of others are untrusted (`x-ruum-content-trust`): name, reasons, role descriptions.
- `docs/DESIGN.md`: a new section 4.2.2 (section 9 below), one line in 7.5, one row in 17.6. `docs/ops/policy.yaml`: approve and suspend are for people only.
- No change to the agent OAuth endpoints, the `Ruum-User` token, the journal or SpiceDB.

## 9. Text for `docs/DESIGN.md`, section 4.2.2

> **Signing in to services outside Ruum.** A service that does not run on Ruum can let people sign in with their Ruum account ("Continue with
> Ruum"). Ruum is then an OpenID Connect provider with an issuer and keys of its own, apart from agent and API tokens; Zitadel still
> signs the person in.
>
> - A service applies, with a reason for each detail that it wants. A platform admin approves a fixed version. An admin of each
>   space enables it for that space and chooses who may use it, with which role. That is the agreement to the data that leaves Ruum; the
>   person sees a notice at the first sign-in.
> - Three levels: a pseudonym and roles (default); also the name; also the e-mail. More needs a new application, and each space enables it again.
> - The pseudonym is random, for one person in one space at one service.
> - The service checks again on an interval (default 1 hour, 5 minutes to 24 hours). A signed event tells it at once about removed access,
>   changed roles, a sign-out and a deleted account. It must confirm a deletion. Ruum records this but cannot force it.
> - A service gets no access to anything in Ruum.

## 10. Draft decision record

The next free number on main is 0011; the integrator checks open branches.

> # 00NN: signing in to services outside Ruum
>
> **Decided by the person (2026-12-22):**
> 1. A platform admin approves each outside service, for now.
> 2. An admin of the space must also enable the service for the space.
> 3. The space admin agrees to the data that leaves Ruum, not each person.
> 4. Confirmed proposals: three levels with a reason for each detail; more details need a new application and a new enabling; a notice without a
>    consent button; a capabilities page and the standard discovery document; signed events with retries for removed access, changed roles, sign-out
>    and deleted account; the service confirms a deletion; recheck of 1 hour by default, 5 minutes to 24 hours, which a space admin may shorten.
>
> **Provisional (this design):**
> 5. The provider is Ruum's core with the issuer `<origin>/v1/signin`, an RS256 key set of its own and no shared endpoint with the agent OAuth
>    server. Not Zitadel, because it knows neither spaces nor roles.
> 6. Confidential services only, with PKCE. The recheck is the refresh token grant, without rotation.
> 7. The rights are rows that only space admins change, not a node, because every member manages the team tree by default.
> 8. The subject is random, for one service, space and person.
> 9. Events use RISC and CAEP types over RFC 8935. The stream management API is not offered.
> 10. The button is "Continue with Ruum". "Sign in with another Ruum" (design 7.5) stays separate and stays on Zitadel.
> 11. The feature is off by default (`RUUM_OUTSIDE_SERVICES`).
>
> **Before it is live for real people:** a qualified person checks points 3 and 4 and the terms against privacy law; the admin origin of
> decision 0006 E-3 exists; accounts can be deleted; AUTH-1 is fixed before the first service with e-mail.

## 11. Cards

The IDs `SI-n` were not found in `docs/` or in the files directly under `panel/`; the integrator checks the branches. Every card with a security
rule gets a mutation whose pattern matches once, and a second-model review. The priority is low, as the owner said.

```markdown
ID:          SI-1 (M)
Goal:        The contracts of section 8, the design text, the decision record, the terms as a draft.
May change:  contracts/, docs/DESIGN.md, docs/STEP3.md, docs/decisions/, docs/ops/policy.yaml,
             crates/ruum-testkit/ (lists, fixtures, permission rules), generated files.
Must not:    product code.
Done when:   redocly and ajv pass, also for the examples; oasdiff shows no error; every operation is
             planned, user-only or protocol, and not_exposed; two reviewers accept, one for security.
After:       the owner's answers to questions 1 and 2
```

```markdown
ID:          SI-2a (M)
Goal:        Services and versions: tables, OutsideStore (memory and Postgres, one conformance suite),
             drafts, sending, the hash, the calculation of what applies (4.1), the off switch.
May change:  migrations/, crates/ruum-core/src/outside/ (new), crates/ruum-api/src/routes/outside.rs (new),
             crates/ruum-server/src/{config,wiring}.rs.
Done when:   a sent version cannot change; an agent, a user token and a member are refused; a table test
             covers each row of "What a new version does"; the isolation suite covers each table; with the
             setting off every path is 404.
After:       SI-1
```

```markdown
ID:          SI-2b (M)
Goal:        Host proof, client secrets, the review by the platform admin.
May change:  migrations/, crates/ruum-core/src/outside/, admin.rs, identity/idempotency.rs (prefixes),
             crates/ruum-api/src/routes/{outside,admin}.rs. The TXT check uses the trait `DomainResolver`
             of apps/domains/resolver.rs as it is.
Done when:   an approval of another hash is 409; a host without proof cannot be sent, and a proof that is
             gone at the approval stops it; an admin with an old sign-in is refused; a secret is never in a
             table dump, a log or a stored answer; a third live secret is refused; suspending works from
             the next request.
After:       SI-2a. The rule "a 202 to the test event first" is switched on by SI-5b, not here.
```

```markdown
ID:          SI-3 (M)
Goal:        Enabling, access and roles in a space: outside::access as the only answer.
May change:  migrations/, crates/ruum-core/src/outside/, tenants/{postgres,memory}.rs (remove_member deletes
             the person's access row), routes/outside.rs.
Done when:   a member who manages the team tree, an agent and a user token cannot enable, change or see access;
             enabling a version that is no longer the newest is 409; "everyone" leaves guests out; a
             removed member has no access in the same transaction and none after a new invitation;
             a deleted account has none; a version with more details or a longer recheck changes nothing until an
             admin enables it, and a new address works at once; a removed role gives nothing; each
             change is in the space's audit log.
After:       SI-2a
```

```markdown
ID:          SI-4a (S)
Goal:        The key file, the RS256 signer with two public keys, the key set and the discovery document.
May change:  crates/ruum-core/src/outside/, routes/outside.rs, crates/ruum-server/src/{config,wiring}.rs, deploy/dev/.
Done when:   an ID token and an event made by the signer are refused by the API, /mcp, WebDAV, the gateway's agent
             path and the agent token endpoint; the root has no openid-configuration; the server does not start
             with the feature on and no key; two servers with one file give one key set.
After:       SI-2a
```

```markdown
ID:          SI-4b (M)
Goal:        A fresh sign-in that Ruum can prove (also a part of ADMIN-4).
May change:  migrations/ (auth_time on sessions, nullable), identity/{mod,oidc,postgres,memory}.rs, routes/auth.rs.
Done when:   start_login can ask for prompt=login and max_age; the auth_time of Zitadel's ID token is kept; a sign-in
             that Zitadel finished from its own session is not fresh; a test against the real Zitadel of
             the dev stack shows that it honours both parameters and sends auth_time.
After:       nothing; it can go first
```

```markdown
ID:          SI-4c (M)
Goal:        authorize, the request cookie, the choice of a space, the notice (API), the code.
May change:  migrations/, crates/ruum-core/src/outside/, routes/{outside,auth}.rs, limits.rs.
Done when:   an unknown or suspended service and a wrong address never cause a redirect; every Set-Cookie is below
             4,096 bytes with the longest allowed request; prompt=login ends after one sign-in, and removing it at
             Zitadel gives login_required; the answer with the code is no-store and is not in the
             idempotency table; a removal that runs at the same time as step 5 leaves either no connection or
             a job that finds it (both orders, with a barrier); two spaces give two subjects.
After:       SI-3, SI-4a, SI-4b
```

```markdown
ID:          SI-4d (M)
Goal:        The token endpoint: code, refresh, userinfo, limits, sign-out.
May change:  crates/ruum-core/src/outside/, identity/{postgres,memory}.rs (end_session), routes/outside.rs, limits.rs.
Done when:   an unmodified OpenID client library signs in, checks the token and refreshes; agent tokens are refused
             by every /v1/signin endpoint; a code fails for another client, address or verifier, after 60 s,
             after a sign-out and twice (the grant ends); a removed person gets invalid_grant at the
             next refresh and 401 at userinfo; roles and name in a refresh are current; name and
             e-mail are absent below their level and an unverified e-mail always; no answer holds the ID of the
             Ruum session; a sign-out ends the grants in two spaces; a grant works after its session was swept;
             wrong secrets do not use up the limit of a service.
After:       SI-4c. The first approval at level 3 also needs AUTH-1.
```

```markdown
ID:          SI-5a (M)
Goal:        Which events exist: jobs, calculating again, "last told", sign-out events, the daily sweep.
May change:  migrations/ (the trigger on memberships), crates/ruum-core/src/outside/events/ (new),
             tenants/ and identity/ (wake after the commit).
Done when:   removing a member, changing a role, disabling, suspending and signing out each give the right
             event once; a change and its reverse before the first try give none; a reverse after a try without
             a 202 gives an event; the sweep finds a change whose job row was deleted by hand, also when the
             grants have ended; a space without an enabling gets no job; an event has no name or e-mail.
After:       SI-4d
```

```markdown
ID:          SI-5b (M)
Goal:        Sending: lease, retries per service, address rules, the test event, warnings.
May change:  crates/ruum-core/src/outside/events/, crates/ruum-core/Cargo.toml (ruum-egress for the address rules; it
             pulls its axum server into the core, so move addr.rs to a small shared crate if the
             reviewer asks), crates/ruum-server/src/{main,config}.rs.
Done when:   no database connection is held during a call (a pool of one and a callback that hangs); a killed
             worker loses no event and a late one cannot overwrite the result of the next; the order holds
             for one connection; a silent service gets one probe at a time and all events after the first 202;
             private, loopback, link-local and mapped addresses, the deny list, another port, a name
             that changes to a private address, and a redirect are refused; a test event before the host proof is refused.
After:       SI-5a
```

```markdown
ID:          SI-6 (M)
Goal:        Deleted accounts: events to every connection, confirmation, the overdue list.
May change:  migrations/ (the trigger on users), crates/ruum-core/src/outside/, routes/{outside,admin}.rs,
             docs/ops/runbooks/ (an overdue deletion).
Done when:   a deletion reaches ended connections and disabled, suspended and closed services in every space; user_id
             is null at once; an older unsent event does not hold it back; 202 alone is not a
             confirmation; a suspended service can confirm, another service cannot; after 30 days the entry
             is overdue and the daily tries stop; 30 days after the confirmation no row holds the subject.
After:       SI-5b, and the account deletion card (T-170), which does not exist yet
```

```markdown
ID:          SI-7a (M)
Goal:        The screens of the person and the space admin (4.2, 4.3, 4.10), in English and Estonian.
May change:  web/src/, docs/ux/.
Done when:   the copywriter and the UX reviewer accept; the notice names the service, space, details,
             reasons and who enabled it, and does not call itself consent; the enabling page has no preselected
             audience and says that Ruum cannot force a deletion; axe passes; a browser test
             runs enable, sign in, remove, refused; no page can be framed.
After:       SI-4d
```

```markdown
ID:          SI-7b (M)
Goal:        The screens of the operator and the platform admin (4.1, 4.10), in English and Estonian.
May change:  web/src/, docs/ux/.
Done when:   the same reviewers accept; the review page shows both versions and sends the hash; a browser test
             runs apply, prove a host, approve, make a secret, suspend.
After:       SI-2b; the lists of events and deletions after SI-5b and SI-6
```

```markdown
ID:          SI-8 (M)
Goal:        The capabilities page, a small example client, and the OpenID conformance test plan.
May change:  web/src/ or docs/ (the public page), contracts/outside/ (the example; not gallery/, which holds
             templates of apps that run on Ruum), crates/ruum-testkit/.
Done when:   a test compares the page with the discovery document; the example shows sign-in, refresh, event
             check and deletion; the basic provider plan of the OpenID Foundation's suite was run against
             a test instance and each deviation is written down.
After:       SI-5b
```

```markdown
ID:          SI-9 (M)
Goal:        Staging and the pilot with the first service.
May change:  deploy/staging/ (the key file, the setting, the deny list, the policy probe), docs/ops/runbooks/.
Done when:   the key was changed once without a failed sign-in; the first service signs in on staging; a removed member
             loses access within a minute by event, and within the interval with the callback off; the runbook
             covers a stolen secret, a stolen key (no day of waiting then), a bad service and a restore from a backup.
             Production stays off until the conditions of the decision record are met.
After:       SI-6, SI-7a, SI-7b, SI-8
```

Order: SI-1, SI-2a; then SI-2b, SI-3 and SI-4a side by side, with SI-4b at any time; then SI-4c, SI-4d; then SI-5a, SI-5b and the screens; then SI-6 and
SI-8; then SI-9. Cards that change `migrations/` go one at a time (`CLAUDE.md`).
The smallest useful part is SI-1 to SI-4d with simple screens. It has a recheck but no events, so it is for tests only.

## 12. Questions for the owner

1. **If a person uses the same service in two spaces (for example at work and privately), should the service see two separate accounts?**
   Recommended: yes. Leaving the job then ends only the work account, and the service cannot connect a person's work and private life. The
   service also gets a random number for the space, so that it can group colleagues. It does not get the space's name.
2. **When a person signs out of Ruum, should they also be signed out of these services?** Recommended: yes for a sign-out that the
   person asks for, no when Ruum's session just runs out. The event for this is already agreed; this says when it is sent.
3. **May the button on outside services say "Continue with Ruum"?** Recommended: yes. "Sign in with Ruum" is already the text for apps on Ruum, and
   one text should not mean two things.
4. **Which services do we accept at first?** Recommended: only services that keep the data in the EU or EEA. The application names the country and
   the space admin sees it. Others can come after the privacy law check.
5. **When a service moves its data to another country, should Ruum turn it off in a space whose admin has not agreed after 30 days?** Recommended: yes. Ruum
   cannot keep the data in the old country, so waiting without an end would make the agreement empty.

Not a question, but it needs a person: somebody qualified must check the terms, and the rule "the space admin agrees, the person gets a notice".

## 13. What was not read or checked

- Nothing was built, run or measured. Limits and the load estimate are guesses.
- Checked online: the RISC and CAEP event names, the push rules of RFC 8935, and the path and RS256 rules of OpenID Connect Discovery, all through page
  summaries. From memory only: RFC 9700, RFC 8417, RFC 7662, the Shared Signals verification event, the behaviour of MCP clients at the root
  discovery address, and how common EdDSA support is.
- Zitadel's options (pairwise subjects, client rules, `prompt` and `max_age` passed on) were not checked. SI-4b must test the last one.
- The needs of the first service come only from the backlog draft. Its code was not read.
- Read in full: `agents/oauth.rs`, `identity/tokens.rs`, `routes/system.rs`, `schema.zed`, `user-token.schema.json`. In part: `routes/auth.rs`, `identity/mod.rs`,
  `app_sign_in.rs`, `admin.rs`, `mailing/outbox.rs`, the admin contract, migrations 0001, 0004, 0006, 0011, 0013 and 0031.
- Not read: `agents/postgres.rs`, the web UI code, `apps/domains.rs` beyond its header (the TXT check may be hard to share), the
  staging edge beyond its path rule, and the open branches. In the staging network policies I saw no outgoing limit for `ruum-server`, but I did not read them all.
- DESIGN, STEP3 and the backlog were read in the parts for this area and by search. STATUS, STEP2 and the decisions were read mostly by search.
- AUTH-1, AUTH-6 and AUTH-11 are findings of `panel/deep1/auth.md`; I did not check them again. (`auth-verified.md` later confirmed all three.)

## 14. Critic

A second agent read this design against the code of `3ab39b5a` and corrected the text above. Nothing was built or run. The main choices stand: a provider in the core,
rows instead of a node, refresh as the recheck, a separate issuer. The owner's decisions were not touched.

### Changed

| # | Severity | What was wrong | Now |
|---|---|---|---|
| 1 | High | `sid` was not defined. With the ID of the Ruum session, two services could join their users, against the random subjects | A random ID per grant; `auth_time` only when asked (4.4) |
| 2 | High | The sender followed the mail outbox, which holds a transaction and row lock while it sends (`mailing/outbox.rs`, `run_once`). A few slow callbacks could take the server's database connections | A lease (4.8, SI-5b). `design-events.md` 2.3 came to the same answer |
| 3 | High | "Last told" ignored a `202` that got lost. Removed, tried, given back: no event, and the service keeps the person out | After a try without `202`, the state is unknown (4.8) |
| 4 | High | 600 calls a minute per service, but 10,000 people at 5 minutes need 2,000. And a count by the public client ID lets anybody block a service | 6,000, counted after the secret check (5) |
| 5 | Medium | A removal at the same moment as a sign-in could miss the new connection, so no event | Row locks at the code and the exchange (4.3) |
| 6 | Medium | A removed person who is invited again got the old access and role back | The row goes with the membership (4.2, SI-3) |
| 7 | Medium | The session start was used as `auth_time`. Zitadel can finish without a question, and `prompt=login` could loop or be removed | Zitadel's own `auth_time`, compared with the request (4.3, new card SI-4b) |
| 8 | Medium | "Web session only" was given to `x-ruum-user-only`, which also accepts user tokens | A check of the session in the code (4.2) |
| 9 | Medium | A suspended service got `invalid_client` everywhere, so it could never confirm a deletion | The confirmation still works (4.1, 4.9) |
| 10 | Medium | Any person could make Ruum call an address with a test event | Host proof first, 10 an hour (4.8) |
| 11 | Medium | The callback check named a deny list that the server does not have, and no network policy limits the server's outgoing calls | A setting, a start check, and the fact in the threat model |
| 12 | Medium | Retries per event would take hours per round for a dead callback | Failures per service, with a probe (4.8) |
| 13 | Medium | A sealed request inside the sealed sign-in cookie: about 4,135 bytes with the design's own limits | A cookie of its own (4.3) |
| 14 | Low | The warning "later than two intervals" would show for each person who is only away | A warning only when a service refreshes nothing for 7 days (4.7) |
| 15 | Low | An admin could enable a version other than the one shown | `409` (4.2) |
| 16 | Low | "Three lookups", but sign-out, the account page, the space choice and the counts also cross spaces | A full list (4.11) |
| 17 | Low | The sweep read live connections only, and so missed lost removals, whose grants have ended | All connections that are not deleted (4.8) |
| 18 | Low | The code in the answer of the notice page would be stored by the idempotency layer (AUTH-8) | `no-store` (4.3) |
| 19 | Low | Discovery left out `request_uri_parameter_supported`, whose default is true | Added (4.6) |

**Removed as needless:** a change of the operator (it would move rows between tenants), the walk over all spaces at a deletion (an index does it), and one migration with all
tables. **Cards:** SI-2, SI-4, SI-5 and SI-7 were too big and are now SI-2a/b, SI-4a to d, SI-5a/b and SI-7a/b. SI-2 also needed the test event of
SI-5; that rule is now switched on by SI-5b.

### Open

1. **Is `userinfo` needed?** The ID token has the same facts. Without it, a leaked access token opens nothing at all, and SI-4d gets smaller. But some client libraries
   may ignore the ID token of a refresh, and the conformance plan probably tests the endpoint. Decide in SI-1, after a look at the library that the first service uses.
2. **Backup restore.** A random subject lives only in the database. People who connected after the backup point get a new account at the service. A calculated subject
   would survive, but it could be made again after a deletion. I kept the random one.
3. **Address rules in the core.** `ruum-egress` as a dependency brings its proxy code along. A small shared crate is cleaner; the reviewer of SI-5b decides.
4. **Zitadel** must honour `prompt=login` and `max_age` and send `auth_time`. Nobody has checked it. SI-4b can go first for this reason.
5. **A stolen session.** The attacker's grants end when the person ends that session. If the session ran out by itself, the grants live on, for at most 90 days, until the
   person ends them in the account page. A shorter number is possible, at the cost of more sign-ins.
6. **Account deletion (T-170) and space deletion** do not exist. The feature must not go live for real people before the first; the second needs the rule of 4.9.
7. **Two answers of the owner** (section 12, questions 1 and 2) still block SI-1.
8. **A service moves its data to another country.** The first draft said that a space stays on its old version until its admin agrees. That works for details and the
   interval, which Ruum controls. It does not work for the country: the service moves the data of everybody. My proposal: each space that has not agreed 30 days after
   the approval is turned off for this service. The owner should decide.

**Not read by the critic:** `agents/postgres.rs`, the web UI, `apps/domains/postgres.rs`, the audit module, `docs/STEP2.md`, most of `docs/STEP3.md` and `docs/STATUS.md`
(search only), the open branches, and the first service's code. The OpenID, RISC, CAEP and RFC statements are from memory. Cookie sizes were calculated with staging-like names.
