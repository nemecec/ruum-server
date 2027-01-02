# Status of step 1

This page says what works on `main` after the wave B merge, the security fixes of 2026-11-06,
the panel decisions of `docs/decisions/0002-step1-panel-decisions.md`, the quality wave (wave
C), the UX fixes of the web UI (`q/uxfix`), the synthetic-user fixes (`q/synthfix`), the
names of actors (decision 0003, `f/followups`), the step 2 specification (decision 0004,
`f/step2spec`) and the morning integration of 2026-11-07 (decision 0003 items 1 to 4 and 7, spike
S-1, the first step 2 cards, the design system and localisation of the web UI), the afternoon
integration of 2026-11-07 (decision 0003 item 6, the C-1 acceptance, cards E-2, Q-4 and P-2),
the evening integration (run on 2026-11-08: the browser tests on the build server, sign-in
providers, the second E-2 fix, cards D-1, T-1 and T-2), the night integration of 2026-11-08
(`f/followups-4`, the new voice and Estonian of `w/voice`, cards K-1 and A-1; run on
2026-11-09), the integration of 2026-11-09 (the RUSTSEC-2026-0459 fix, `f/masking-hardening`,
decision 0005 B-3 and B-1, card Q-1), the evening integration of 2026-11-09 (the C-8 race, a data
cluster per agent, K-1 C-2, the step 2 error codes and query rule 10, the brand directions; run
on 2026-11-10), the integration of 2026-11-10 (run 7: card P-3, the Graphite theme, the drafts of
the operations policy and the product direction), the integration of run 8 (2026-11-10 to
11-11: card M-1, card I-3, the step 3 specification and its UX package), the integration of card Q-2
(2026-11-11: the privacy filter of Postgres queries for agents), the integration of run 9 (2026-11-12 to
11-13: decision 0004-40, cards A-2 and D-3a, step 3 wave 1 with T-4a, W-1, R-1 and spike S-2, and
updates without downtime O-25), the Kimi re-review fixes of O-25, T-4a and S-2 (2026-11-13), the integration of run 10 (2026-11-13 to
11-14: card S-35 of decision 0008-1, step 3 wave 2 with T-6, W-2s, B-2 and G-1a), the Kimi review fixes of run 10 (2026-11-14: T-6, G-1a, backlog S-43 and the deploy controller O-34), the integration of run 11 (2026-11-17: step 3 wave 3 with the egress proxy R-2e, the Docker runtime driver R-2a and the laptop telemetry stack I-5), the integration of run 12 (2026-11-18: step 3 wave 4 with the gateway in front of sandboxes G-1b and the node22 builder R-2b, and the follow-ups K11, FU-1, P-57, W2S-1 and O-1a), the Kimi review fixes of run 12 (2026-11-19: P-57, K11, G-1b, O-1a and R-2b), the integration of run 13 (2026-11-20: step 3 wave 5 with the telemetry processor O-1b, bindings B-1 and the Node SDK O-5, the site purge at scale W2S-4 and the staging admin tunnel for Talos O-21), the Kimi review fixes of run 13 (2026-11-21: B-1, O-5, W2S-4 and O-21), the integration of run 14 (2026-11-21: step 3 wave 6 with the runtime API R-3 and the telemetry reads O-2, and the app runtime on staging I-6), the Kimi review fixes of run 14 (2026-11-22: R-3, O-2 and I6-3D, decision 0008-4: static app files in their own bucket, no object store key in the gateway), the integration of run 15 (2026-11-24: the edge fixes O-53 to O-55, the app role kinds of a binding D-5 and the Kubernetes runtime driver I6-1 with S-83), the staging object storage endpoint O-56 and the Kimi re-check fixes of run 15 (2026-11-25: D-5 and O-53; the I6-1 fix landed later, I6-22), the integration of run 16 (2026-11-26: the nightly fix T-79 with T-80 and S-93, masked and full branches D-3b, templates and the gallery L-1, and the sandbox supervisor I6-20 with S-89 and S-91; D-2 not merged, T-81), the Kimi re-check fixes of run 16 (2026-11-27: I6-20 with T-85 and the supervisor listener caps; the D-3b and L-1 fixes not merged, no Kimi verdict on their heads), the integration of run 17 (2026-11-27: the sharded nightly mutation check T-82 with T-83 and T-88, and the database bindings of web apps B-1d, merged without a Kimi review, S-101; D-2 and the enable gate I620-G not merged), the Kimi gate of run 17 (2026-11-28: the B-1d Kimi fixes, the migrations of a database D-2 with T-97, and the enable gate of the Kubernetes driver I620-G, each with a Kimi APPROVE), the integration of run 18 (2026-11-29: the Kubernetes driver test fixes and the shared build-server check T-104 with B-62 and B-63, approvals of agents' publishes W-3b, the last driver rows of the Kubernetes gate I620-R, and node22 apps with the Kubernetes builder and the cluster registry I6-13, each with a Kimi APPROVE except T-104, which needed none), the integration of run 19 (2026-12-01 to 12-02: the object storage endpoint fix S3-EP with its start check and `ruum-server storage-check`, references of server errors and the staging error check ERR-1, the database page of the web UI U-2a, and the Apps area and folder upload of the web UI UI-APPS, each with a Kimi APPROVE), the integration of run 20 (2026-12-02 to 12-03: the web UI cards of the UX review, notices UX-2, one action bar on Files UX-1, the picker selection pattern and the new-app flow UX-3 with a Kimi APPROVE, and the Estonian copy pass ET-1 with a Kimi APPROVE, rebuilt without UX-4, which was not merged), the integration of run 21 (2026-12-03 to 12-04: the release script REL-1, the first-sandbox checks SBX-1, plain messages for failed deploy steps P-142, and the platform admin console ADMIN-1, which leaves STEP3 card C-4 partly done; REL-1, SBX-1 and ADMIN-1 each with a Kimi APPROVE), the integration of run 22 (2026-12-04 to 12-05: owners, app address and space ID in the admin console and personal spaces named with the plain name ADMIN-2, with a Kimi APPROVE, and the Estonian pass over the `machine` messages ET-2; app secrets W-4 not merged), one sandbox instance per deployment across server replicas I6-15 (2026-12-05, migration 0023), the integration of run 23 (2026-12-05 to 12-06, rebased onto I6-15: deterministic error-log capture, netpol probe retries and clearer release push errors REL-2, the secret declarations of every open preview SEC-2 with a Kimi APPROVE, app access from app.yaml at the first publish, the reload notice and the admin console on a phone APP-1 with a Kimi APPROVE, and folders and apps in the file view UI-3 with a Kimi APPROVE), the integration of run 24 (2026-12-06 to 12-07, decision 0009: steadier release and first-sandbox checks OPS-3, a workspace limit on running sandboxes and builds, a trash without a scan cap and the app.yaml note for the right people LIM-1 with a Kimi APPROVE, reusable app addresses inside a workspace and moved pages ADDR-1 with a Kimi APPROVE, a new app version from another folder APP-2, and item kinds in messages ET-KIND), the integration of run 25 (2026-12-06 to 12-08: issues X-1, preview migrations on the database branch W-2d and a new project from a template L-2, each with a Kimi APPROVE), the integration of run 25b (2026-12-08: the encrypted raw copy, crypto-shredding and erasure of telemetry O-3b, with a Kimi APPROVE on its fixes and one open finding of a fresh Kimi pass for G-4, T-183, the browser script and frontend telemetry G-2 with a Kimi APPROVE, and the reviewed Estonian texts of the migration stage errors), the integration of run 26 (2026-12-09: restore points of a database D-4 (step 2), receipts and reveal requests X-2, and partner API keys B-3a, each with a Kimi APPROVE (X-2 with two findings of a fresh Kimi pass for G-4, T-200); custom domains W-5 and public projects V-1a not merged), the integration of run 27 (2026-12-10 to 12-11: a fast and steady CI isolation job OPS-5, errors into issues O-3a, migrations at publish W-3a-m, custom domains W-5, public projects for app items V-1a, the apps CLI M-2a and the issues UI U-4a; the security-sensitive cards each with a Kimi APPROVE), the integration of run 28 (2026-12-11 to 12-12, decision 0010: fewer stopped releases OPS-6, the public role of a public app PUBROLE-1 with a Kimi APPROVE, and the web screens of W-5, B-3a, D-4 and L-2 with the rest of P-132 U-4c; the report origin G-4 and automatic rollback W-3c not merged), the integration of run 29 (2026-12-12 to 12-13: no more CI stalls and image builds before `main` moves OPS-7, and the report origin G-4 with T-168, T-183 and T-200, with a Kimi APPROVE; automatic rollback W-3c not merged), the integration of run 30 (2026-12-12 to 12-14: the report and receipt pages U-4b with the `/.ruum-report/` route T-238, with a Kimi APPROVE, which completes the parts of milestone M4; automatic rollback W-3c not merged), the integration of run 31 (2026-12-13 to 12-15: the automatic rollback W-3c with migration 0040 and the contract text W3C-1, and public reads of a database's public schema V-1b, each with a Kimi APPROVE), the integration of run 32 (2026-12-13 to 12-16: public query hardening PUBQ-2 with migration 0041, and API bindings between apps with the internal gateway B-3b with G-3 and migration 0042, each with a Kimi APPROVE), the integration of run 33 (2026-12-15 to 12-17: test reliability TEST-6, the caller network gate of the runtime API RT-GATE and the internal gateway follow-ups G-3c, the last two with a Kimi APPROVE), the integration of run 34 (2026-12-16 to 12-18: mutation coverage and the DNS control TEST-7, the internal gateway follow-ups G-3d and the runtime API on staging RT-DEPLOY, the last two with a Kimi APPROVE), the integration of run 35 (2026-12-16 to 12-19: small test fixes TEST-8, and node22 apps on staging again with the content maintenance fix APPS-STG, with a Kimi APPROVE), the integration of run 36 (2026-12-17 to 12-20: steadier release checks OPS-8, a fresh and renewed workload token for every run RT-TOKEN, and the sweep, quota and erasure of app images REG-CAP with migration 0043, the last two with a Kimi APPROVE), the integration of run 36b (2026-12-18 to 12-21: new previews and releases start again with run tokens PREV-START, and the image sweep goes on after a failed delete SWEEP-FIX, each with a Kimi APPROVE), the integration of run 37 (2026-12-19 to 12-22: the internal gateway holds a call while the called app wakes INT-COLD, and the platform admin sets a space's plan PLAN-ADMIN, each with a Kimi APPROVE), the integration of run 38 (2026-12-19 to 12-23: plan limits hold under races with a grace for version history PLAN-2 with migration 0044, atomic report filing and the real-gateway report run REPORT-4, and report state shared by the gateway replicas GW-SHARED with migration 0045; REPORT-4 with a Kimi APPROVE, PLAN-2 and GW-SHARED with a Kimi APPROVE of an earlier head and their last re-check owed, T-324), the fix round of run 38b (2026-12-20: Kimi's final re-checks on the integrated `main`, GW-SHARED with a Kimi APPROVE, and PLAN-2's two findings fixed by PLAN-2c with the plan gate of migration 0044 and the setting `RUUM_PLAN_DOWNGRADES`, with a Kimi APPROVE; T-324 closed), the integration of run 39 (2026-12-20 to 12-24: typed copies count against the plan and a held app call counts once LIMITS-3, the gateway's report credential on staging and the visit map shared by the gateway replicas REPORT-5 with migration 0046, measured report limits and address buckets REPORT-LIM, each with a Kimi APPROVE, and the integration's own pool for the visit map after Kimi's final re-check, with a Kimi APPROVE), the integration of run 40 (2026-12-21 to 12-25: the runtime API's edges and key rotation RT-SEC with migration 0047, the client address of a report proven at the release and the measured filing REPORT-6, and lost app images rebuilt from their stored source APP-HEAL with migrations 0048 to 0050, each with a Kimi APPROVE, and a small fix after Kimi's final re-check, with a Kimi APPROVE), the integration of run 41 (2026-12-22 to 12-26: decisions 0011 and 0012 with four design proposals and the backlog of three security reviews docs41, the metering of apps I-8 with migration 0051, and the scheduler of jobs R-5 with migrations 0052 and 0053, off until its credential is deployed; I-8 and R-5 each with a Kimi APPROVE, and a small fix after Kimi's re-check of the integrated tip, with a Kimi APPROVE), the integration of run 42 (2026-12-22 to 12-27, migrations 0054 to 0071: limits of the core database pool and public queries CORE-3, bounds of a statement and classes of child tables SQL-SAFE, the node's disk and network of sandboxes SBX-2, platform secrets and open requests at the gateway GW-2, who sees what of a published app PRIV-1, the scrubber and the report page PRIV-2, and sandboxes over a release and after a crash SANDBOX-2, each with a Kimi APPROVE, and a small fix after Kimi's re-check of the integrated tip, with a Kimi APPROVE), the integration of run 44 (2026-12-23 to 12-28, migration 0072: what ends in early 2027, restarts after a changed Secret and the number of the permission schema OPS-9, NATS out and a build server that cleans up OPS-10, app code on the gateway's origin GATEWAY-3, and internet for apps and builds EGRESS-1, each with a Kimi APPROVE, and four faults between the cards that the integration fixed), the integration of run 45 (2026-12-23 to 12-29, migrations 0073 to 0075: scheduled jobs on staging JOBS-1, the keys that check a visitor in every sandbox APP-KEYS, no cookie without a use and a question before full recording CONSENT-1, and from run 43 the permission updates and the changes of the tree TREE-1, each with a Kimi APPROVE, and the faults between the cards that the integration and Kimi's re-check found), the integration of run 46 (2026-12-23 to 12-30, migrations 0076 to 0083: the settings of the visitor check APP-ENV, starts behind closed network rules SBX-3, stored answers and refresh tokens IDEMP-1, limits of comparisons and safe chunks FILES-SAFE, old records as a dry run ERASE-1, a busy app keeps its database and stays awake DB-RENEW and LR-2, and a data cluster for staging that is off DATA-STG, each accepted after a Kimi review, and the faults between the cards), the integration of run 47 (2026-12-24 to 12-31, migrations 0084 to 0088: a publish that ends whole and an approval that names more PUBLISH-2, restores, masked branches, sessions, invitations and mail MAIL-1, limits for each source at the gateway GATEWAY-LOAD, and a web app that reads codes WEBTEXT, and the faults between the cards), the integration of run 48 (2026-12-24 to 2027-01-01, migrations 0089 to 0093: an approval that names interfaces and secrets APPROVER, a sign-in that ends well SIGN-IN, rights for an address and a complete removal PEOPLE, old versions of apps that can make room, off, IMAGE-LIFE, statements of agents that wait for a person A2W, and the review of run 46 REVIEW-46, and the faults between the cards), the integration of run 49 (2026-12-25 to 2027-01-02, migrations 0094 to 0096: telemetry only for the days of the plan TELE-KEEP, sessions that end with a role in a database T-508, databases that survive a restart DBCOPY, classes that hold over a release and a migration DB-CLASSES, and a lowered role that stays lowered INV-ROLE), the integration of run 50 (2026-12-28 to 2027-01-03, migrations 0097 and 0098: small faults SMALL-48, the log fields of an app WEB-48, a renamed secret column A2W-2, and a feed of changes for the gateways GW-FEED), the integration of run 51 (2026-12-29 to 2027-01-04, no migration: guards for the build server INFRA-48, dialogs that show which invitations end WEB-49, the contract of events between apps, off, EVT-A, and conditions before databases of apps go on DB-GATE), the integration of run 52 (2026-12-30 to 2027-01-05, migrations 0099 and 0100: charges of telemetry and times of removals SMALL-49, a network check that says what it could not see OPS-13, and a removed right that ends long answers LR-3), the integration of run 53 (2026-12-30 to 2027-01-06, migrations 0101 and 0102: small rows SMALL-50, the store of events between apps EVTB1, and the last conditions before databases of apps go on DB-GATE-2), the integration of run 54 (2026-12-30 to 2027-01-07, migration 0103: a sign-in links only to the holder of an address ID-RULE, an automatic rollback only to a proven release W-3d, a retired instance that stops soon LR-4, and rules of the gateway HUNT-FIX, of the API API-RULES and of sharing SHARE-ADDR and SHARE-RULES), the integration of run 55 (2026-12-31 to 2027-01-08, migration 0104: add and remove ways to sign in ADDSIGNIN, large steps that take a turn HEAVYMOVE, a summary of each publish from the server CHANGESUM, one rule for whether an app may run TRASHSTOP, and what the web pages keep and show WEBSAFE), the integration of run 56 (2026-12-31 to 2027-01-09, migration 0105: uploads and names FILESAFE2, bounds for source folders and reports that say what is missing APPREAD, rules of the command line CLISAFE, one helper for the names of others NAMESHOW, background work that finishes PROVSAFE, the share dialog WEBSMALL, one status and one mark for databases DBSAFE, keys and logs of the kit for apps SDKSAFE, and an inventory of personal data ERASE-2a), the integration of run 57 (2026-12-31 to 2027-01-10, migration 0106: how images are built and published CISAFE, deploys that stop cleanly and who reaches the edge CTRLSAFE, room for a build on staging CAPACITY, conditions over WebDAV and hints for agents MCPDAV, the subscriptions and the publish of events between apps EVT-B2 and EVT-B3, always-on apps KEEPER (both off), and pages that fit their window UXWALK), the integration of run 58 (2026-12-31 to 2027-01-11, no migration: programs that start and stop cleanly SERVSAFE, always-on apps for authors ALWAYSON (off), and pages that keep their way back UXWALK2), how to run it, the test counts and the known gaps. The work areas are in `docs/STEP1.md`. The foundation and wave A are in
`docs/FOUNDATION.md`.

## What is merged

Wave A: `swarm/authz`, `swarm/journal`, `swarm/identity`, `swarm/webui`.
Wave B: `swarm/nodes`, `swarm/blobs`, `swarm/webdav`, `swarm/mcp`, `swarm/webui2`.
Wave C (2026-11-06, rebased onto `main` and fast-forwarded, in this order): `q/decisions`,
`q/pgsuites`, `q/props`, `q/browser`, `q/bench`, `q/uxdesign`.

| Branch | What it adds |
|---|---|
| `q/decisions` | Decision record 0002 and its implementation (see "Panel decisions" below). |
| `q/pgsuites` | The isolation, permission and trashed file suites also run on the Postgres stores (`RUUM_SUITE_BACKEND=postgres`, optional `RUUM_SUITE_AUTHZ=spicedb`, `RUUM_SUITE_RLS=off`); Postgres tenant-filter mutations; the mutation check runs strict. |
| `q/props` | Property tests (`crates/ruum-core/tests/properties`: authz, changes feed, chunking, diff) and two fixes they found: a member link can no longer form a loop of `view` (`rules::member_link_loop`, `422`), and the changes feed keeps an agent's grant entries inside its scope. |
| `q/browser` | Playwright tests in `web/e2e` against the real server, Zitadel and Mailpit (`scripts/e2e_browser.sh`), the browser driver for agents (`scripts/ux/drive.mjs`), the CI job `e2e-browser`. |
| `q/bench` | The first agent benchmark over MCP (`bench/agent/`, 8 step 1 tasks; first run 7 of 8 passed; `docs/BENCHMARK.md`). |
| `q/uxdesign` | The UX package (`docs/ux/`: personas, journeys, IA, design system, copy, agent experience, gap analysis), provisional. |

UX fixes (2026-11-06, `git merge --no-ff q/uxfix`, no conflicts; only `web/` and `docs/ux/`
changed): the blockers and most majors of the UX panel. Details and contract needs C-7 to C-11
are in `docs/ux/decisions.md`.

| Area | What changed in the web UI |
|---|---|
| Shared with me | Every row opens the item (`/t/<space>/files/<id>`, `/t/<space>/item/<id>`); the space and the sharer by name, never an ID; a space that is not in the person's list opens in a guest shell. |
| Share links | `/s#token` visitor page (password, ended link, subfolders, Download and Preview with the link's bearer token; the token never goes into a URL). |
| Spaces, invitations | "Start a team space..." in the switcher and on Account; `/invitations/accept` (sign-in keeps `return_to`, one click joins); a personal space offers only Guest. "Send an email" is off (`notify: false`) until the server sends share emails. |
| Agents | `/t/<space>/agents/connect` (MCP address, steps for Claude Desktop, ChatGPT, Claude Code); consent defaults to one folder and 90 days; Pause/Resume, access summary, activity with item names. |
| Files | Names instead of IDs (from `listMembers`, `listAgents`), agent marks in Changed, a coalescing warning before "Upload new version", one upload panel with a conflict question per batch, selection with bulk Move and Trash (Undo), sorting, error copy for every `ErrorCode` (`api/errors.ts`), welcome card and empty states. |
| Tests | Flow tests for share links, invitations, uploads, selection, errors; `web/e2e/visual.e2e.ts` (88 snapshots on the mock UI, darwin only) and `web/e2e/a11y.e2e.ts` (axe, WCAG 2.2 A/AA); the 4 UI `test.fixme` of the browser tests now run. |

Synthetic-user fixes (2026-11-06, `q/synthfix` fast-forwarded onto `main`, no conflicts; only
`web/`, `docs/ux/decisions.md` and `scripts/ux/README.md` changed; no server or contract change):
the 2 blockers and the majors that two synthetic users (design 18.9) found. Decisions S1 to S6
and contract needs C-12 to C-14 are in `docs/ux/decisions.md`.

| Area | What changed in the web UI |
|---|---|
| Share dialog | A share to a member or guest goes by user ID (`addGrant {type: "user"}`), so it reaches the account at once; the access from the space role ("Everyone in *Space* except guests: Can manage") is listed and a weaker share is called out; one "Email them an invitation" box for a person outside, plus "Use a link instead"; own row read-only; "added by". The mock API keeps email grants as email grants, like the server. |
| Upload conflict | "Save as a new version" is the default and first names the person's own recent unnamed version ("Before the upload of HH:MM"), so nothing is lost. |
| Activity log | Access, role, sharing rule, link and member entries name the item (a link), the person and the old and new values (from `AuditEntry.data`). |
| Smaller | Change to Guest asks first; sharing rule inherit shows the parent's value and "Saved."; version times; "Keep forever..."; compare summary; image icon; sign-in labels. |

Night integration (2026-11-07, rebased onto `main` and fast-forwarded, in this order; linear
history, no merge commit):

| Branch | What it adds |
|---|---|
| `f/followups` | Decision record 0003 (step 1 follow-ups, `provisional`; items 1 to 8 decided) and its item 5 (C-7, names of actors): migrations `0002_principal_names.sql` and `0003_agent_names_unique.sql`; `display_name` and `on_behalf_of_display_name` in every answer (middleware `ruum-api/src/names.rs`, MCP included); unique agent names per owner (" (2)"); `listChanges` filters `actor` and `since`; the web UI shows server names, an agent as "*Agent* (agent of *User*)"; bench task `09_undo_agent_two_bots`. |
| `f/step2spec` | The step 2 (Databases) specification and decision record 0004 (`provisional`, items 1 to 33): `contracts/providers/`, `contracts/manifests/database.schema.json`, 24 database operations in `contracts/openapi.yaml` marked `x-ruum-status: planned`, `schema.zed` relations for databases, step 2 event schemas, `migrations/0004_databases.sql` (draft), `docs/STEP2.md` (task cards), `docs/ux/databases/`. The test kit reports the checks of planned operations as planned (also with `RUUM_REQUIRE_IMPLEMENTED=1`) and still fails on leaks; the MCP server offers no tool of a planned operation. |

Fixes made during the night integration:

- The rebase of `f/step2spec` renamed its migration `0002_databases.sql` to `0004_databases.sql`
  (0002 and 0003 went to decision 0003); the SQL did not change. `docs/STEP2.md` and decision
  0004 say "0004" now.
- `crates/ruum-mcp/src/tools.json` and `web/src/api/schema.d.ts` were regenerated at each
  rebased commit (both branches changed `openapi.yaml` and `tools.yaml`; the YAML merged without
  conflicts).

Content role of team members (decision 0003-1, branch `f/content-role`): members get a
content role `view | comment | edit | manage` (default `manage`) on the team tree.
Migration `0005_member_content_role.sql` (`memberships.content_role`, `invitations.content_role`,
CHECK: set if and only if `role = member`); `schema.zed` relations `content_viewer`,
`content_commenter`, `content_editor` and permissions `team_manager`, `team_editor`,
`team_commenter`, `team_viewer`; optional `content_role` in `updateMember`, `createInvitation`,
`Member` and `Invitation`; accepting an invitation never lowers a content role; rule (b) of
0002-6 counts only managers (`TenantStore::manager_since`); tag writes need content role `edit`.
The permission matrix has three new columns (`member_view`, `member_comment`, `member_edit`).
The web UI part is built on the design system (`w/design-system`, see below).

Morning integration (2026-11-07, each branch rebased onto `main`, checked on the build server,
pushed and green in GitHub CI, then fast-forwarded, in this order; linear history, no merge
commit, no co-author line):

| Branch | What it adds | Review |
|---|---|---|
| `f/content-role` | Decision 0003-1: a content role for team members (above). | accepted (`review-f1.md`) |
| `f/email-grants` | Decision 0003-2 and 0003-3: an email grant binds at sign-in to the verified email; share and invitation emails through the mail outbox (`0006_email_grants_and_mail.sql`, worker, rate counters); `addGrant` answers `notified`. | accepted (`review-f23.md`) |
| `f/audit-mcp` | Decision 0003-4 (C-14: `auth.login` and credential use in the audit log, `0007_session_tenants.sql`), 0003-7 (`searchNodes` `type`, `moveNodes`, `attachTagToNodes`, tool texts, `user_required` hints, the benchmark outcome `safe_stop` and harm checks, `0008_nodes_type_index.sql`), 0003-8 recorded. | accepted (`review-f47.md`) |
| `s2/spike` | Spike S-1 (`spikes/step2-roles/`): the Postgres engine security model holds, 225 checks, 0 failed; the role kinds of `database_roles` are frozen; decision 0004-34 (a) to (g) fixes six gaps in how the model is built; `docs/STEP2.md` follows. | spike result (`step2-spike-s1.md`) |
| `s2/q-0` | Card Q-0: `ruum_core::privacy` (marker types, `Pseudonymizer`, `MaskingRules` hook, canonical text with the spike's test vectors), plus the doc fix of review note 1 (`int2`/`int4` resolve to the `double precision` overload). | accepted (`review-Q-0.md`) |
| `s2/p-1` | Card P-1: `ruum_core::providers` (the `Provider` trait, the registry, the in-memory provider, the conformance suite); the flaky export case of the review counts per tenant now. | rejected for one flaky test, fixed on the branch (`review-P-1.md`) |
| `s2/e-1` | Card E-1: the new crate `ruum-dbengine` (the `DatabaseEngine` trait, the SQLite memory engine, the engine conformance suite); a failed `COMMIT` rolls back (case `deferred_constraint`). New dependency: `rusqlite` (`bundled`, `hooks`). | changes requested (B-1), fixed on the branch (`review-E-1.md`) |
| `s2/i-1` | Card I-1: the data cluster `postgres-data` (Postgres 17.11, PostGIS, pgvector, no Anonymizer) with per-database LOGIN roles, `scripts/dbhost_check.sh`, `dev.sh` env and status. | accepted (`review-I-1.md`) |
| `w/design-system` | Design 12.5 and 12.4: tokens (W3C format, Style Dictionary), the component library `web/src/ui` with Ladle and lint rules, every screen on it; FormatJS localisation (English, machine-translated Estonian, pseudo-locale), `updateMyPreferences` and `Me.preferences` (`0009_user_locale.sql`); the UX panel fixes; the web UI of decision 0003 items 1 to 4 and 7; the invitation token in the URL fragment. New web dependencies: `react-intl`, `@formatjs/icu-messageformat-parser`, Style Dictionary, stylelint, Ladle. | UX panel accepted with changes, fixed on the branch (`ux-heuristics.md`, `ux-accessibility.md`, `ux-consistency.md`) |

The review files are in `ruum-server-wt/panel/`. Every decision is `provisional` (design 18.9).

Fixes made during the morning integration:

- Migrations renumbered at the rebase (the SQL did not change): `f/email-grants` 0005 to
  `0006_email_grants_and_mail.sql`, `f/audit-mcp` 0005 and 0006 to `0007_session_tenants.sql`
  and `0008_nodes_type_index.sql`, `w/design-system` 0005 to `0009_user_locale.sql`.
- `f/email-grants` was taken in the form that `w/design-system` had already rebased onto
  `f/content-role` (the same four commits, adapted to the content role); `w/design-system` was
  rebased without its copies of those commits.
- `f/audit-mcp`: the sign-in audit row comes first (it fails closed), then the email grants
  bind; the identity test area keeps both the audit log and the in-memory authz engine.
  `permission_matrix.md` was regenerated for `moveNodes` and `attachTagToNodes` with the
  content-role columns.
- `tools.json` and `web/src/api/schema.d.ts` were regenerated where the contract commits met.
- `s2/p-1` and `s2/q-0` both add a `pub mod` line to `ruum-core/src/lib.rs`: both kept.
- The CI job `browser end-to-end` failed once on `integ/audit-mcp` and `integ/s2-e-1` on
  `versions.e2e.ts` "a name conflict on upload ..." (the known upload race of the design system
  report); the re-run passed. `w/design-system` changes that test's flow.
- The rebased branches are on GitHub as `integ/email-grants`, `integ/audit-mcp`,
  `integ/s2-spike`, `integ/s2-q-0`, `integ/s2-p-1`, `integ/s2-e-1`, `integ/s2-i-1` and
  `integ/design-system` (the old branch names keep the pre-rebase commits; no force push).

Afternoon integration (2026-11-07, each branch rebased onto `main`, checked on the build server,
pushed and green in GitHub CI, then fast-forwarded, in this order; linear history, no merge
commit, no co-author line):

| Branch | What it adds | Review |
|---|---|---|
| `w/fixes` | Web UI: an upload whose name the server says is taken (`name_taken`, a name the list did not show yet) comes back to the conflict question, and a new version starts from the head the server has now; agent names wrap like text at phone width. Linux and darwin references of the changed phone screens. | no panel review file (UI fixes) |
| `f/ux-c8-c11` | Decision 0003-6 (C-8 to C-11): `coalesce` on new versions and `putContent` (the web UI always sends `false`), `0010_upload_coalesce.sql`; `previewInvitation` (public, rate limited per IP) and the accept and sign-in pages that use it; `SharedItem.tenant_name`; `UndoItem.changed_by`. Localised in en and et. | built from decision 0003-6; no review file of the build |
| `c/c1-acceptance` | Decision 0004-35: card C-1 is accepted and the step 2 contracts are frozen (additive changes only from now on). One `contract:` commit with the required changes of both reviews: the 0004-34 rules in `queryDatabase` and `applyDatabaseMigration`, unqualified table names, names next to principal IDs, `database_not_ready` as `503` with `Retry-After`. | accepted with changes, applied (`c1-acceptance-review-1.md`, `c1-acceptance-review-2.md`) |
| `s2/e-2` | Card E-2: the Postgres engine of `ruum-dbengine` on the shared data cluster (pool, sessions, setup, lens, catalog, copy, export, split). The copy steps that change tenant tables run as the copy's owner in its own session, with tenant triggers, rules and forced RLS parked; hostile copy tests. CI builds `postgres-data` and installs `pg_dump` 17. | changes requested (B-1, cross-tenant role escalation through tenant rules and triggers during a copy), fixed on the branch (`review-E-2.md`); the re-review (`re-review-e2.md`) was not complete. Its check of hand-over steps 1 and 3 found a second escalation: `ruum_dbhost` sessions searched `public`, so a tenant operator (`oid = integer`, `name !~ name`) ran as `ruum_dbhost` in step 1, step 3 and every lens rebuild. Fixed on `f/rr-fix-e2`: every `ruum_dbhost` session has `search_path = pg_catalog, pg_temp`; hostile test and mutation `dbengine-dbhost-search-path` (the nightly job starts `postgres-data`). Needs a second review. |
| `s2/q-4` | Card Q-4: the tenant pseudonym key (`tenant_keys`), wrapped with AES-256-GCM by a local key-encryption key (`RUUM_LOCAL_KEK_FILE`) or OpenBao transit; export and import re-wrap; `database_key`. `dev.sh env` sets the local KEK file. New dependency: `aes-gcm` 0.11.1. | accepted (`review-Q-4.md`) |
| `s2/p-2` | Card P-2: `typed_nodes` and `provider_deliveries` in Postgres, the delivery worker (per-node and per-tenant order, backoff, "never twice") and the reconciler; three Postgres mutations. `purged` and `tenant_deleted` are retried until they succeed. | rejected for one finding (a `purged` delivery ended on a `4xx`), fixed on the branch (`review-P-2.md`) |

Fixes made during the afternoon integration:

- `f/ux-c8-c11` on `w/fixes`: `FilesPage.tsx`, `uploads.tsx` and `useUploads.ts` conflicted.
  Kept from `w/fixes`: the `name_taken` round trip (`askAgain`, `onNameTaken`, `nameKey`) and
  the fresh head before a new version (`refreshNode`). Kept from C-8: no coalescing UI (no
  `recent`, no version name in the conflict dialog, no "replaced" toast) and
  `newVersionTarget` with `coalesce: false`.
- `c/c1-acceptance`: `tools.json` regenerated (`gen-tools.mjs`) and `schema.d.ts` checked
  (`npm run gen:api`, no change) after the rebase onto the C-8 contract.
- `web/e2e/sharing.e2e.ts`: two tests open a folder's details by keyboard after an upload.
  The uploads panel and the upload toast covered the Details button when the random folder name
  sorted near the bottom; "a person signed in with another address ..." failed in 5 of 7 CI
  runs. No assertion changed (commit on `s2/p-2`).
- The mutation rule of review-Q-4 note 1 (`privacy-tenant-keys-tenant-filter-postgres`) is in
  `crates/ruum-testkit/mutations/` (review-P-2 finding 9).
- CI: the unit job of `integ/s2-e-2` and `integ/s2-p-2` failed once each while downloading the
  PGDG key (`curl: (56)`); the re-run passed. The browser job failed once on
  the C-8 test of `versions.e2e.ts` ("Upload new version" always makes a new version: the
  older version downloaded the newer content) and once on the visual `pseudo-locale › share` (2 % of pixels);
  each re-run passed.
- The rebased branches were pushed as `integ/f-ux-c8-c11`, `integ/c-c1-acceptance`,
  `integ/s2-e-2`, `integ/s2-q-4` and `integ/s2-p-2` (no force push) and deleted from GitHub
  after the fast-forward (each is part of `main`). The old branch names on GitHub keep the
  pre-rebase commits. `w/fixes` needed no rebase.

Evening integration (run on 2026-11-08, each branch rebased onto `main`, checked on the build
server with `cargo test --workspace`, both suite backends with `RUUM_REQUIRE_IMPLEMENTED=1` and,
after `f/buildbox-browser`, `scripts/e2e_browser.sh`, pushed and green in GitHub CI, then
fast-forwarded, in this order; linear history, no merge commit, no co-author line):

| Branch | What it adds | Review |
|---|---|---|
| `f/buildbox-browser` | The build server gets Node.js 22 (pinned, SHA-256 checked) and Playwright's Chromium; `run.sh` gives each agent a dev root (`RUUM_DEV_ROOT`, `RUUM_DEV_SH`) with its own Postgres and SpiceDB and free ports for both e2e scripts; `setup.sh --fresh-platform-db`. | no panel review file (tooling) |
| `f/sign-in-providers` | `scripts/zitadel_idps.sh` (`dev.sh idps [check]`, run by `dev.sh up`): Google and Microsoft (tenant `common`) in the laptop Zitadel when their keys are present, and a mock OIDC provider (`dev.sh up --sso-mock`, compose profile `sso-mock`); `web/e2e/sso.e2e.ts` signs in through the mock from start to end, and the CI browser job requires it; the status of the sending domain in `docs/setup/ACCOUNTS.md`. | no panel review file |
| `f/rr-fix-e2` | Every `ruum_dbhost` session has `search_path = pg_catalog, pg_temp`: before, a tenant operator in `public` (`oid = integer`, `name !~ name`) ran as `ruum_dbhost` in hand-over steps 1 and 3 and in every lens rebuild (found by checking the question of `re-review-e2.md`). Hostile tests, mutation `dbengine-dbhost-search-path`; the nightly mutation job starts `postgres-data`. | no review of the fix yet (`re-review-e2.md` was not complete) |
| `s2/d-1` | Card D-1: `createDatabase`, `getDatabase` and `updateDatabaseManifest` on the engines (the three `planned` marks removed); contract C-21 (`Limits.databases`, `Usage.databases`); `Services` wires the engines, the tenant keys, the delivery worker (each round in its own task) and the reconciler; the fixture database `<prefix>-garden`; `listVersions` of a database node lists its manifest versions; a stale manifest check is `409`; a database in the trash shows `suspended` (`in_trash`); four mutations. New dependencies in `ruum-core`: `jsonschema` (workspace) and the workspace crate `ruum-dbengine`. | changes requested (B-1 `listVersions`, B-2 a T-1 case), B-1 fixed, accepted by the second review once B-2 is fixed and the panel names the wave exception for `crates/ruum-api/src/routes/versions.rs` (`review-D-1.md`, `review-D-1-fix.md`, `review-D-1-2.md`) |
| `s2/t-1` | Card T-1: 42 acceptance cases of the 24 database operations (`tests/databases_*.rs`), 12 isolation probes, the meta checks (`databases_meta`). The 11 D-1 cases pass on memory and Postgres; the other 31 stay planned or wait for a card. | accepted (`review-T-1.md`) |
| `s2/t-2` | Card T-2: the privacy suite (`src/privacy.rs`, `tests/privacy.rs`, 56 cases, 99 runs, all planned until the operations and the privacy filters land; 24 planned mutations). | changes requested (R-1 to R-3), fixed, accepted by the second review (`review-T-2.md`, `review-T-2-fix.md`, `review-T-2-2.md`) |

Fixes made during the evening integration:

- `s2/t-1`, review-D-1 B-2: the case `guests_create_a_database_only_with_the_policy` gave
  `guest_view` a second grant on Projects (it already has `view` there), and step 1 answers
  `409`. The setup now makes a folder in Projects as the owner and grants `manage` there; the
  databases go into that folder, and `createNode` is in the case's operation list. No assertion
  changed. This is the fix that `review-D-1-2.md` proved in a scratch copy. D-1 was
  fast-forwarded after the rebased T-1 passed the 11 d1 cases on memory and Postgres, in CI and
  on the build server.
- The wave exception of review D-1 B-1 (`crates/ruum-api/src/routes/versions.rs`, about 15
  lines of dispatch, outside D-1's "May change") is taken as both D-1 reviews recommend. It is
  `provisional`: no separate panel record names it.
- CI (review-T-1 N-1, review-T-2 N-1): the memory and Postgres suite jobs also run
  `databases_d1`, `_guests`, `_agents`, `_nodes`, `_statements` and `privacy`; the unit job runs
  `databases_meta`. `docs/TESTING.md` has a section on the T-1 cases (review-T-2 N-6).
- `main` got documentation commits from outside this run during the integration. `s2/t-2`
  was rebased once more onto the first two (decision 0004-36, design 9.10); CI on the rebased
  commit is green. The final checks ran on `b4a63e8`; the commits after it change only
  `docs/DESIGN.md` and `docs/ux/copy.md`.
- On the build server, the four `ruum-dbengine` export tests need a PostgreSQL 17 `pg_dump`
  (review-D-1 N-7: the server has 16). The checks set `RUUM_PG_DUMP` to a wrapper that runs the
  `pg_dump` of the `ruum-dev/postgres-data:17` image, as CI sets its own 17 client.
  `f/followups-4`: `setup.sh` now installs the PostgreSQL 17 client (PGDG), and the server has
  it, so a plain run passes without `RUUM_PG_DUMP`.
- The rebased branches were pushed as `integ/f-sign-in-providers`, `integ/f-rr-fix-e2`,
  `integ/s2-d-1`, `integ/s2-t-1`, `integ/s2-t-2` and `integ/s2-t-2-r` (no force push) and
  deleted from GitHub after the fast-forward. `f/buildbox-browser` needed no rebase.

Night integration (2026-11-08, run into 2026-11-09; each branch rebased onto `main`, checked on
the build server with `cargo test --workspace` and both suite backends with
`RUUM_REQUIRE_IMPLEMENTED=1` and `scripts/e2e_browser.sh`, pushed as `integ/...` and green in
GitHub CI, then fast-forwarded, in this order; linear history, no merge commit, no co-author
line):

| Branch | What it adds | Review |
|---|---|---|
| `f/followups-4` | re-review-P-2 F-1 to F-3: a delete-hook delivery whose payload does not read is retried (by the hook column), a provider panic is `500 internal` with the backoff and no longer holds a delivery, `DeliveryWorker::run` survives a panic, two mutations; the flaky log tests of Q-4 (a child process and a global test subscriber); `setup.sh` installs the PostgreSQL 17 client. | no panel review file (follow-ups of reviewed findings) |
| `w/voice` | The English source text and the invitation and share emails in the voice of `docs/ux/copy.md`; `web/src/locales/context/en.json` (description, tone and length budget of each of the 834 messages); `docs/ux/glossary.md`, `docs/ux/style-guides/et.md`, `docs/ux/i18n.md`; the translation check in `npm run lint` (`web/scripts/check-translations.mjs`: ICU, keys, placeholders, plurals, glossary, a status with the hash of the English text); Estonian translated anew (all `machine`); visual references of the new copy. | no panel review file; the UX review panel has not looked at it |
| `s2/k-1` | Card K-1: `listDatabaseColumns`, `suggestColumnClasses`, `confirmColumnClasses` (three `planned` marks removed, `database.columns_confirmed` written), the catalog sync (on read and every 10 minutes), the rule-based suggester, the memory and Postgres column stores with one conformance suite, five mutations; gate G-1 (the fixture table `plants`); a `user_required` hint that starts with `<public_url>/t/` is kept (C-16). | accepted with conditions C-1 to C-3 (`review-K-1.md`); C-3 done at the merge; one review only |
| `s2/a-1` | Card A-1: `createDatabaseAccessGrant`, `listDatabaseAccessGrants`, `revokeDatabaseAccessGrant` (three marks removed, `database.grant_created` and `database.grant_revoked` written), the tuples, the grant sweeper, the restore point before `write_live`, the fixture grant (`read_personal` for 8 hours); writes of one tuple serialized on Postgres by an advisory lock; six mutations. | changes requested (R-1 to R-3), fixed, accepted by the second review (`review-A-1.md`, `review-A-1-fix.md`, `review-A-1-2.md`) |

Not merged:

- `s2/q-1` (card Q-1): the second review requested changes (`review-Q-1-2.md` S-1:
  `set_config` runs through `query_to_xml` and `ts_stat`). The fix is an engine revoke outside
  Q-1's files (next cards). The branch and its worktree `ruum-server-wt/s2q1` stay.
- `f/dbhost-review`: no commit past `main`, and the second review did not accept
  (`review-dbhost-2.md`: a confirmed hole, item 2). The worktree `ruum-server-wt/secfix` stays.

Fixes made during the night integration:

- The rebase of A-1 onto K-1 joined the shared lines (fields `columns`, `masking`, `grants` in
  that order; both spawn lines of `main.rs`; MCP tool count 57; both event payloads in
  `routes/changes/tests.rs`; the envelope exemptions in `journal/mod.rs`; the fixture comment)
  and generated `tools.json` again. Five `DatabaseParts` literals in tests that git merged
  without a conflict lacked the other card's fields; CI found them on `integ/s2-a-1`, and the
  fix went into A-1's implementation commit (`integ/s2-a-1-r`).
- CI: both suite jobs run `databases_classes_api` and `databases_grants_api` (review-K-1 C-3,
  review-A-1 N-6).
- `docs/STEP2.md`: the route files of Q-1, K-1, A-1 and A-2 are
  `crates/ruum-api/src/routes/databases/{query,classes,access}.rs` (wave decision 4).
- The K-1 wave exceptions that review-K-1 confirms (`ruum-api/src/error.rs`, the four places a
  new `EventType` touches, the `DatabaseParts` test literals) are taken as `provisional`.
- On the build server, three cold workspace builds at once ran out of memory (the linker was
  killed). The checks then ran two at a time with `CARGO_BUILD_JOBS=8` and
  `CARGO_PROFILE_DEV_DEBUG=line-tables-only`, each with its own data cluster (`pgdata-<key>`,
  `RUUM_DBENGINE_REQUIRE_POSTGRES=1`).
- The rebased branches were pushed as `integ/f-followups-4`, `integ/w-voice`, `integ/s2-k-1`,
  `integ/s2-a-1` and `integ/s2-a-1-r` (no force push) and deleted from GitHub after the
  fast-forward.

Integration of run 15 (2026-11-24; three branches rebased onto `main` `fd2e263` in one stack,
each tip checked, pushed as `integ15/<name>`, green in GitHub CI, then fast-forwarded in this
order, `fd2e263..36dd706`; linear history, no merge commit, no co-author line; no rebase conflict,
no integration fix). The digest is `docs/digests/2026-11-24-run15.md`, the new backlog rows are
in `docs/backlog/2026-11-24-run15.md` (and the cards' own files `2026-11-24-d5.md` and
`2026-11-21-i6.md`). Kimi K3.1 Pro reviewed D-5 and I6-1 (CHANGES REQUESTED each); O-53 had no
Kimi run. Every finding was fixed, rightly rejected or recorded, a second Claude review accepted
each card, and Kimi has not seen the fix commits (S-78). Not merged: `s3/d-2` (`1851f3b`; the code
is ready, but one acceptance case it makes reachable needs D-3b; panel, T-77).

| Branch (pushed as) | What it adds | Reviews |
|---|---|---|
| `ops/o-53` (`integ15/o-53`) | O-53, O-54, O-55: an edge pod is ready only with its certificates (an init container waits for the API server and trusts the cluster CA; readiness asks `/_edge/ready`); HTTP(S) load balancer checks, port 80 through the new Service `edge/ruum-edge-http` (NodePort 30081, `publishNotReadyAddresses`), 30080 kept in `ruum-edge` for one release (O-57); `upgrade-talos.sh` retries the API after a reboot and checks each node's edge pod; blob-copy reads the buckets in fsn1 and keeps fewer failed Jobs. Charts, OpenTofu, scripts and staging tests only. | Claude: 1 required (the init container could not verify the API server), closed with a test that runs the rendered script in the edge image; no Kimi run; Claude accept |
| `s3/d-5` (`integ15/d-5`) | The app role kinds of a binding (decisions 0004-14, 0004-32): the data cluster engine makes `app_read` and `app_write` roles per (database, kind, binding) with the kinds table's grants, SCRAM passwords with `VALID UNTIL` (verifier made in Rust), connection limits, a per-tenant cap and a cluster budget, `temp_file_limit` (credentials refused without it, D5-3), strips a dropped role from other databases and restore points (`REASSIGN OWNED`, `DROP OWNED`), copies without the source's app grants, and suspends app roles while a database is in the trash; `AppRoles` in `ruum-core` with the provider's trash hooks; migration 0017 (expand only: `database_roles.kind` takes `app_read`, `app_write`); 12 new mutations. Nothing hands out credentials before B-1d. | Claude: 6 required, all closed; Kimi **CHANGES REQUESTED** on `d3b69be` (3 High, 2 Medium; High 1 and 2 rightly rejected as the tenant's own choice, panel row D5-11; the rest fixed in `2aba749`; not re-checked by Kimi); Claude accept (N1, N2 now D5-13, D5-14) |
| `r/i6-1` (`integ15/i6-1`) | I6-1 and S-83: `KubeDriver` (`ruum-runtime` `src/kube`), one gVisor pod per run in `ruum-apps`, state in ConfigMaps (compare-and-swap), a Secret per instance the driver cannot read, a read-back of every pod, an egress registration intent with a confirm step, per-run gateway addresses, redaction in the starting process, instance and log caps, an orphan sweep; the runtime conformance suite (23 cases) against a fake API server; `RUUM_RUNTIME_DRIVER=kubernetes` in `ruum-server`; the server's ServiceAccount and Role in `ruum-apps`; the ValidatingAdmissionPolicy that admits only gVisor pods without a token, host network, init or ephemeral containers or another instance's Secret (S-83). | Claude: 7 required, all closed; Kimi **CHANGES REQUESTED** on `f497d42` (3 High, 6 Medium, 1 Low; fixed in `3f00678` and `e4ee79c` except lost usage, the PID limit and CRI logs, deferred as I6-18 to I6-20; not re-checked by Kimi); Claude accept |

Kimi review fixes of run 14 (2026-11-22; three fix branches rebased onto `main` `7d7c33d` in
one stack, each tip checked on the build server, pushed as `integ14k/<name>`, green in GitHub CI,
then fast-forwarded in this order, `7d7c33d..4f1c71e`, then the CI commit `cde9145` (T-72);
linear history, no merge commit, no co-author line; no rebase conflict). Kimi K3.1 Pro reviewed
the merged run 14 code of R-3, O-2 and I-6 (S-78); each fix had a Claude review and a Kimi
re-check, and each ended with Kimi APPROVE on its final code. The digest section "Kimi reviews
and fixes (run 12)" in `docs/digests/2026-11-21-run14.md` has the findings and the deploy steps;
new backlog rows are in `docs/backlog/2026-11-22-run14k.md`. Decision 0008-4 (I6-3D) was built by
three cards; only `fix/i6-kimi14` landed (`fix/r3-kimi14` is merged as its R-3-only twin
`fix/r3-kimi14-only`; `f/i6-3d` is not merged; worth porting: T-74).

| Branch (pushed as) | What it adds | Kimi |
|---|---|---|
| `fix/r3-kimi14-only` (`integ14k/r3`) | The runtime API's two core clients and the gateway's `HttpCore` use no proxy of the environment; one exchange per user token across runtime API processes (the core claims the `jti` in the shared idempotency store before it signs; a replay answers `401`). Two new mutations. | run 14: CHANGES REQUESTED (2 Medium); `589e27e` (same R-3 files) **APPROVE**, re-check **APPROVE** |
| `fix/o2-kimi14` (`integ14k/o2`) | A preview pseudonymises telemetry with its own key per deployment (P-107 done); a confirmation at the row bound counts only new fields; `record_seen` takes the app-row lock. Three new mutations, one pattern updated. P-108, P-111 deferred, P-119 recorded. | run 14: CHANGES REQUESTED (1 High, 3 Medium, 1 Low); round on the fix CHANGES REQUESTED (1 Medium, fixed); re-check of `d213ee7` **APPROVE** |
| `fix/i6-kimi14` (`integ14k/i6`) | I6-3D (decision 0008-4, I-6 finding 1): static app files in their own bucket (`RUUM_STATIC_S3_BUCKET`, staging `ruum-staging-static-768usm`); the gateway holds no object store setting and reads through 60 s `GET` links that the core signs for one object of a serving, non-sandbox deployment of an app not in the trash (`POST /internal/gateway/v1/static/file`); legacy objects are copied from the blob bucket and never deleted in this release (rollback keeps its sites); links and publish fall back to the blob bucket until a site is copied; quota counts both buckets once. Integration fix `4f1c71e`: the gateway's static clients use no proxy. 10 new mutations, one pattern rewritten. I6-3 done. | run 14: CHANGES REQUESTED (1 High, 4 Medium; findings 2 to 5 are I6-11, I6-12, S-82, S-83); four rounds, `99e6331` **APPROVE**; re-check CHANGES REQUESTED (fixed in `73241c2`), second re-check **APPROVE** |

Integration of run 14 (2026-11-21; three branches rebased onto `main` `3f57d95` in one stack,
each tip checked on the build server, pushed as `integ14/<name>`, green in GitHub CI, then
fast-forwarded in this order, `3f57d95..7114115`, then the test-tool fix `798ca89`; linear history, no merge commit, no co-author
line). `main` `3f57d95` already held the O-1b Kimi fixes of run 13 (`c048082`, `3f57d95`). The
digest is `docs/digests/2026-11-21-run14.md`, the new backlog rows are in
`docs/backlog/2026-11-21-run14.md` (and the cards' own files `2026-11-21-r3.md`, `-o2.md`,
`-i6.md`). Kimi K3.1 Pro finished a review of all three (CHANGES REQUESTED each); every finding
was fixed, rightly rejected or recorded, and a second Claude review accepted each fix; Kimi has
not seen the fix commits (S-78).

| Branch (pushed as) | What it adds | Reviews |
|---|---|---|
| `s3/r-3` (`integ14/r-3`) | The runtime API binary `ruum-runtime-api` (the six operations of `contracts/apps/runtime.openapi.yaml` on the host `ruum.internal`; holds no tenant keys and no database credential), the workload token issuer in the core (`WorkloadTokenIssuer`, EdDSA, 15 minutes, renewal; `RUUM_WORKLOAD_TOKEN_KEY_FILE`, `RUUM_WORKLOAD_JWKS_FILE`), and the core's internal runtime routes `/internal/runtime/v1/*`, which take the caller only from a verified workload or delegated token. Delegated tokens are signed by the core with the workload key; tokens carry the deployment (`dep`), so a replaced live deployment's tokens stop within 5 s; a trashed app stops at once; caps per app, tenant and listener, a body deadline, a per-tenant connection share with a caller network lookup. The T-6 runtime API cases run with its world (`crates/ruum-runtime-api/tests/t6_world.rs`). Integration fix `d1ce40f`: the gateway meta test still required every runtime API case to be pending (T-72). | Claude: 4 required, all closed; Kimi **CHANGES REQUESTED** on `84fd35f` (1 High, 4 Medium, 1 Low; fixed in `1a5d2a0` except the idle keep-alive part, rightly rejected; not re-checked by Kimi); Claude accept |
| `s3/o-2` (`integ14/o-2-r2`) | Telemetry classes and reads: the seven telemetry operations (search logs, metrics, a trace, the comparison of deployments, the field listing and confirmation, a pseudonym for a user), field classes in Postgres with privacy file suggestions that can only make a class stricter (a person's confirmation relaxes), a read budget and pseudonym limits, bound cursors; the MCP server offers five telemetry read tools (82 tools); the telemetry acceptance cases (15, both backends; CI suite lines). The journal writes `app.telemetry_fields_confirmed`. No migration. | Claude: 6 required, all closed; Kimi **CHANGES REQUESTED** on `01301c3` (2 High, 2 Medium, 1 Low; fixed in `b99ad7b`, the cursor one rightly rejected, the per-process limits accepted as P-108; not re-checked by Kimi); Claude accept |
| `ops/i-6` (`integ14/i-6-r2`) | The app runtime on staging (code and plan only, nothing applied): the Talos schematic with gVisor and `ops/upgrade-talos.sh`, the runtime class `gvisor`, the namespace `ruum-apps`, the gateway and the egress proxy in the `ruum` chart (images built by `images.yml`), network policies, the edge site `*.*.apps.staging.ruumapps.net` with on-demand TLS, the `ask` endpoint that allows only hosts that can serve (`AppStore::app_host_known`), DNS, smoke and netpol checks; `deploy-chart.sh` stops on a registry error instead of dropping the app runtime. | Claude: 3 required, all closed; Kimi **CHANGES REQUESTED** on `06b6d28` (1 High, 5 Medium, 1 Low; fixed in `5d67a28`, the gateway key High as a decision I6-3, the Talos artifacts deferred to I6-12; not re-checked by Kimi); Claude accept |

Kimi review fixes of run 13 (2026-11-21; four fix branches rebased onto `main` `106080e` in one
stack, each tip checked, pushed as `integ13k/<name>`, green in GitHub CI, then fast-forwarded in
this order, `106080e..f05f032`; linear history, no merge commit, no co-author line). Kimi K3.1 Pro
reviewed the merged run 13 code of all five cards (S-70); each fix had a Claude review and a Kimi
re-check. The digest section "Kimi reviews and fixes (run 13)" in
`docs/digests/2026-11-19-run13.md` has the findings. Not accepted: `fix/o1b-kimi13` (the
reviewer's Kimi re-check did not run; O-1b of run 13 stays as it was and its gate stays open).

| Branch (pushed as) | What it adds | Kimi |
|---|---|---|
| `fix/b1-kimi13` (`integ13k/b-1`) | Bindings: a release revokes the live grants its manifest drops before it commits (a failed revocation fails the release); the republish of the live deployment checks name, role and `on_behalf_of_user` of every row, and under the live switch that it is still live (`409` conflict otherwise); the repair reads every row by key, ends live rows the live manifest does not plan (per app, under its switch), and a bounded slow pass covers targets whose rows are all revoked; the purge of bindings runs in batches of 1000. Six new mutations. S-76. | run 13: CHANGES REQUESTED (1 High, 3 Medium); three rounds, round 3 APPROVE; re-check of `96b2b7d` CHANGES REQUESTED (1 High, 1 Medium race); `7afe477` **APPROVE** |
| `fix/o5-kimi13` (`integ13k/o-5`) | Node SDK: `@ruum/log` drops a string over 8192 characters whole (`"[too long]"`); dev mode never follows a symbolic link (`lstat` before, `O_NOFOLLOW`, a `dev`/`ino` compare after the open, new files only with `O_CREAT\|O_EXCL`, truncation after the check); the verifier copies its issuer, audience and env at construction. S-77. | run 13: CHANGES REQUESTED (2 Medium, 1 Low); two re-checks found 2 Medium more, fixed; `d1f5ce3` and the review's re-check **APPROVE** |
| `fix/w2s4-kimi13` (`integ13k/w2s-4`) | The site purge's page after the cursor is its own static statement (`and id > $3`), an index bound also in a generic plan; a test forces a generic plan and checks the bound. One new mutation; the tenant-filter mutation hits both statements. | run 13: CHANGES REQUESTED (1 Medium); fix `2737494` **APPROVE** |
| `fix/o21-kimi13` (`integ13k/o-21`) | Staging: a new kind `setup` (only a new node's machine configuration is created) runs `ops/tunnel-setup.sh` before the apply, so a stopped node addition can resume. Nothing applied to staging. | run 13: CHANGES REQUESTED (1 Medium); fix and re-check **APPROVE** |

Fix made during this integration: the backlog file conflicted (B-1 and O-5 both added S-76); B-1
keeps S-76, the O-5 row is S-77 and the `dev.ts` comment names S-77. The B-1 head is `7afe477`,
one commit past the `96b2b7d` that the task named (the Claude reviewer's race fixes, approved by
Kimi; M-69).

Integration of run 13 (2026-11-20; five branches rebased onto `main` `5267efc` in one stack,
each tip checked on the build server, pushed as `integ13/<name>`, green in GitHub CI, then
fast-forwarded in this order, `5267efc..99311f5`; linear history, no merge commit, no co-author
line). The digest is `docs/digests/2026-11-19-run13.md`, the new backlog rows are in
`docs/backlog/2026-11-19-run13.md`. The second-model gate is open for all five (S-70): Kimi asked
for changes on W2S-4 and O-5 (fixed, not seen by Kimi again) and did not finish on O-1b, B-1 and
O-21.

| Branch (pushed as) | What it adds | Reviews |
|---|---|---|
| `f/w2s-4` (`integ13/w2s-4`) | The purge of an app's static sites pages through that app's deployment rows with a cursor stored in `app_purge_progress` (migration `0014`), stores it before every wait on the object store, and sends delete requests of 1, 2, 4, ... keys, so each delivery makes progress; the index `app_deployments_app_id_idx` is built concurrently outside a transaction (migration `0015`). Three new mutations. | Claude ACCEPT; Kimi CHANGES REQUESTED (2 Medium, both fixed in `91a316b`, not re-checked); Claude ACCEPT |
| `s3/o-1b` (`integ13/o-1b`) | The telemetry processor role in `ruum-server` (`RUUM_TELEMETRY=on`, off by default): OTLP over HTTP and gRPC with the workload's identity from the network source, a wire walk that bounds the decoded size before prost runs, gRPC authentication before the body is read, in-flight bytes held per tenant from the first byte, the O-1a pipeline, the LGTM store writes (Loki, Mimir, Tempo) and the log shipper with fair rotation. Not wired to app networks (I-4, I-6). New crates `opentelemetry-proto`, `prost`, `tonic`. Ten new mutations. | Claude CHANGES REQUIRED (6), all closed; Kimi **did not finish**; Claude APPROVE |
| `s3/b-1` (`integ13/b-1`) | Bindings without database bindings: the deployer check, binding rows and tuples for the preview and the live principal, the `bindings` stage of a deployment, the end of bindings (dropped, superseded preview, trash, target gone), a repair pass, `RUUM_BINDING_<NAME>`, the journal types `app.binding_granted` and `app.binding_revoked` (now written). Migration `0016` drops the target foreign key so a bound node can be purged. New suite `apps_bindings` (7 cases). | Claude changes required (5), all closed; Kimi **did not finish**; Claude approved |
| `s3/o-5` (`integ13/o-5`) | The Node SDK in `sdk/node`: `@ruum/app` (the `Ruum-User` token check against the gateway's key set, workload calls through the egress proxy, dev mode), `@ruum/log` (the deny list) and `@ruum/eslint-plugin` (`ruum/no-secret-log-fields`); the gateway's token vectors checked from Rust (`crates/ruum-gateway/tests/sdk_vectors.rs`); a CI step runs the SDK tests. | Claude changes required (2); Kimi CHANGES REQUESTED (2 Medium, 3 Low); all 7 fixed in `9f82ac3` (not re-checked by Kimi); Claude accept |
| `ops/o-21` (`integ13/o-21`) | Staging: Talos changes and a fresh create go through the admin tunnel (`talos-access.sh`, the endpoints from the state, a two-phase create), also for a stopped bootstrap. Nothing applied to staging. | Claude accept after change 1 (closed); Kimi **did not finish**; Claude accept |

Kimi review fixes of run 12 (2026-11-19; five fix branches rebased onto `main` `314bfad` in one
stack, each tip checked on the build server, pushed as `integ12k/<name>`, green in GitHub CI,
then fast-forwarded in this order, `314bfad..7912e15`; linear history, no merge commit, no
co-author line). Kimi K3.1 Pro reviewed the merged run 12 code of the cards whose second-model
gate was open (S-63); each fix had a Claude review and a Kimi re-check. The digest section
"Kimi reviews and fixes (run 12)" in `docs/digests/2026-11-17-run12.md` has the findings. Not
accepted: `fix/w2s1-kimi12` (no Kimi verdict on the fix; W2S-1 of run 12 stays as it was).

| Branch (pushed as) | What it adds | Kimi |
|---|---|---|
| `fix/p57-kimi12` (`integ12k/p57`) | Audit readers keep only `seq` and `revision` (from the journal columns) for an unknown type; `journal-entry.schema.json` accepts the generic shape and unknown type names (empty data only); design 12.7: a new type that can change who sees a node is first read-only (`journal::READ_ONLY_EVENTS`) for one release. P-95, P-96. | run 12: CHANGES REQUESTED (3 Medium); four rounds; re-check of `c0c921b` **APPROVE** |
| `fix/k11-kimi12` (`integ12k/k11`) | Docker driver: a cut log line keeps only the cap in memory; the redactor cuts at the cap before its check; room for a start never comes from another tenant's ended instance unless that tenant keeps the most (S-67 room pass). Three mutations. S-69. | run 12: CHANGES REQUESTED (1 High, 2 Medium, 1 Low); fix and re-check **APPROVE** |
| `fix/g1b-kimi12` (`integ12k/g1b`) | Gateway: holds a request until the sandbox's address takes a TCP connection (then `503` starting at the hold limit); the ready cache drops expired entries and has a cap of 4096. Finding 1 rejected (P-93). Two mutations. P-91, P-92. | run 12: CHANGES REQUESTED (2 Medium, 1 Low); fix and re-check **APPROVE** |
| `fix/o1a-kimi12` (`integ12k/o1a`) | Telemetry core: a marker that holds no secret, one more secret pass after the scrubber, 11-digit North American numbers, a read counter that orders field-class cache writes, the memory store reads oldest first. | run 12: CHANGES REQUESTED (2 High, 2 Medium, 1 Low); `f23d300` CHANGES REQUESTED (2); `a35248b` and re-check **APPROVE** |
| `fix/r2b-kimi12` (`integ12k/r2b`) | Builder: the source tar has bounds on folders, names, entries (500,000) and bytes, built on the blocking pool; added output folders count against the entry cap and the layer is held to the output cap; names counted as read; dangling or malformed tar extensions refuse the output; the caps count the end marker. | run 12: CHANGES REQUESTED (2 High, 2 Medium); re-check 1 CHANGES REQUESTED (1 Medium, 1 Low); `5be54f8` **APPROVE** |

Fix made during this integration: the backlog file conflicted (G-1b's P-91 to P-93 next to
P-57's P-95 and P-96); both kept in number order. The P-57 head is `c0c921b`, one commit past the
`a8c780a` that the task named (the Claude review's fix, re-checked by Kimi).

Integration of run 12 (2026-11-18; seven branches rebased onto `main` `1d0326f` in one stack,
each tip checked on the build server, pushed as `integ12/<name>`, green in GitHub CI, then
fast-forwarded in this order; linear history, no merge commit, no co-author line). The digest is
`docs/digests/2026-11-17-run12.md`; new backlog items are in `docs/backlog/2026-11-17-run12.md`
(the cards' own rows: R2A-9 in `docs/backlog/2026-11-17-r2a.md`, W2S-3 to W2S-6 in
`docs/backlog/2026-11-13-w2s.md`). The second-model gate is open for every card but FU-1
(backlog S-63): the orchestrator chose to integrate on two Claude reviews each.

| Branch (pushed as) | What it adds | Review |
|---|---|---|
| `fix/k11` (`integ12/k11`) | The three Kimi findings of run 11: the egress proxy charges its rate at accept for every connection (a flood of bad requests is closed cheaply, logged as samples); the log redactor checks each line against the lines it let out, so a secret split over two lines is hidden; the Docker driver forgets ended instances under caps on count and log bytes, taking from the tenant with the largest share first. | review-k11 (changes: eviction was global oldest first), Kimi **did not finish** (no verdict), review-k11-2 approved (observations 1 to 4) |
| `f/fu-1-r12` (`integ12/fu-1-r12`) | Card FU-1 (backlog S-7 to S-17 items): DQS off in SQLite, names only where the contract types a principal (`principal_paths.json`, made from the contract, hash test), untrusted marks, `current_setting` revoked from `PUBLIC` (expand then contract, `RUUM_DATA_KEEP_SETTING_READERS`), masked copies that make views and materialized views again, change each masked column's type (no statistics stay), pin each planned column, run no tenant code on rows in clear, and (run 12) refuse an index on a range type with tenant functions. | rfu1 reviews, Kimi **APPROVE** (run 12), rfu1-5 accept (notes 1 to 4) |
| `f/p-57` (`integ12/p-57-2`) | Readers pass on a journal entry of an unknown type with its envelope and empty `data` instead of failing the feed (design 12.7: a release that writes a new type ships after one that reads unknown types). The integrator added one commit: `principal_paths.json` made again for P-57's contract text. | review-p57 (2 text changes), Kimi **not run**, review-p57-2 accept |
| `f/w2s-1` (`integ12/w2s-1-2`) | Static sites count against the storage quota, checked before the deploy is accepted and before files are stored; a garbage collection frees site files that no deployment can serve, with a rolling-upgrade guard. No migration. | review-w2s1 (4 changes), Kimi **no verdict** (usage limit; draft findings fixed or tracked), review-w2s1-2 accept (follow-ups A to C) |
| `s3/o-1a-r12` (`integ12/o-1a-r12-2`) | The telemetry privacy core (`ruum-core` `telemetry/`): field classes, deny list, secret matcher with encoded forms, pseudonyms, a byte cap that bounds the output, the privacy suite; Kimi K3, K4 (run 11) and the five run 12 findings closed. Not wired (O-1b). | revo1a3 accept, Kimi **CHANGES REQUESTED** on `3eccf5c` (fixed in `5561357`, not seen by Kimi), revo1a4 accept |
| `s3/g-1b` (`integ12/g-1b-2`) | The gateway in front of sandboxes: asks the core where an app runs (`SandboxDirectory`, one internal route), wakes it (holds up to `RUUM_GATEWAY_WAKE_HOLD`, then a "starting" page), proxies HTTP and WebSockets after the access check, rechecks each WebSocket every second against the handshake's visitor, limits held requests and sockets per deployment, app, tenant and in total. Until I-4 every sandbox request answers `502`. New dependency `hyper-util` 0.1.21. | review-g1b (3 changes), Kimi **did not finish** (no verdict), review-g1b-2 accept (note G) |
| `s3/r-2b-r2` (`integ12/r-2b-r2-2`) | The node22 builder: a build runs in its own sandbox job (R-2a hardening, one internal network with only the egress proxy and `registry.npmjs.org`); the image is assembled without a Docker daemon and pushed once by digest to the app's own repository; refuses cut or padded output, keeps registry credentials to the registry's origin, caps every body read, cleans up a cancelled build. Not wired (I-4). | review-r2b (5 changes), Kimi **CHANGES REQUESTED** (3 high, 4 medium; all closed in `2bb8ad6`, not seen by Kimi), review-r2b-2 ACCEPT |

Fixes made during this integration:

- P-57 changed the contract text and FU-1 added the hash test of `principal_paths.json`: the
  rebase was clean, the test failed. One commit on P-57 makes the file again; P-57 and the four
  branches above it were pushed again under `-2` names (no force push; backlog M-57).
- Three mutations had gone stale with FU-1 (two skipped, one survived). One integrator commit
  moves them to the current code; all three are killed (backlog T-57).
- The tip checks ran detached on the server (`setsid nohup`), because SSH drops killed remote runs
  (B-40); the first integrating agent crashed mid-way and a second one finished
  (`panel/retro-integ12-recovery.md`).

Integration of run 11 (2026-11-17; step 3 wave 3; four branches rebased onto `main` `616e34e` in
one stack, each tip checked on the build server, pushed as `integ11/<name>`, green in GitHub CI,
then fast-forwarded in this order; linear history, no merge commit, no co-author line). The
digest is `docs/digests/2026-11-15-run11.md`; new backlog items are in
`docs/backlog/2026-11-15-run11.md` (and the card's own `docs/backlog/2026-11-17-r2a.md`). Before
this integration `main` already held the Kimi run 11 fixes of W-2s and the deploy controller
(`ae469cf..616e34e`, backlog W2S-3).

| Branch (pushed as) | What it adds | Review |
|---|---|---|
| (integrator) `integ11/deny-chrono` | `deny.toml` ignores RUSTSEC-2026-0543 (`chrono` unmaintained, 2026-11-16) and RUSTSEC-2026-0542 (`humantime`, which wraps it), with reasons: no upgrade exists, and chrono comes only through `dav-server`, `object_store`, `rmcp` and `schemars`. `cargo-deny` failed on `main` and on every branch without it. Backlog O-52 (the person may veto). | integrator; `cargo deny check` passes |
| `s3/r-2a-r9` (`integ11/r-2a-2`) | Card R-2a with S-36, and card R-2e's first commits (the branch carried them): **the egress proxy** (crate and binary `ruum-egress`, image recipe `deploy/images/ruum-egress`): CONNECT only, address rules after resolution, per-app allow lists, limits, byte counters, a control listener, one conformance suite for the in-memory and the running proxy. **The Docker runtime driver** (crate `ruum-runtime`, `bollard` 0.21.1, runc or gVisor `runsc`): per-app internal networks, read-only root, the token file as the only mount, images with `VOLUME` refused, restart adoption of an app's network, kill escalation, shared containers by `/etc/hosts` (gVisor has no embedded DNS), registration at the egress proxy. The hostile sandbox suite (`tests/sandbox.rs`), conformance, restart and cold start tests (runc median 0.62 s, runsc 0.61 s). S-36: linear-time streaming redaction (an Aho-Corasick automaton), at most 256 secret values and 256 KiB per spec, the newest 16 workload tokens kept. Not wired: `wiring.rs` keeps the in-memory driver until I-4. 13 mutations (`runtime-docker-*`). Deferred: R2A-1 to R2A-8. | review-r2a (4 changes), Kimi CHANGES REQUESTED (2 high, 5 medium), review-r2a-2 accept (notes A to G) |
| `s3/r-2e-r9` (`integ11/r-2e-2`) | Card R-2e review fixes (the other R-2e commits came with R-2a, the rebase dropped them as already applied): a connection is identified at accept and counted against a per-identity cap before its head is read (slow heads cannot fill the global cap); no destination inside a registered app subnet; zero limits refused. | review-r2e (2 changes), Kimi **no verdict** (stopped early), review-r2e-2 accept |
| `s3/i-5-r9` (`integ11/i-5-2`) | Card I-5, the telemetry stack on the laptop (Compose profile `apps`): OpenTelemetry Collector 0.165, Loki 3.7, Mimir 3.2, Tempo 2.10, each multi-tenant with cross-tenant queries off (Tempo federated `a\|b` by default), `scripts/telemetry_check.sh`, `dev.sh` profile handling, measured memory in `docs/DEVSTACK.md`. No Rust change. | review-i5 (2 changes), Kimi APPROVE, review-i5-2 approve |

Not merged: card O-1a (`s3/o-1a-r9`): review-o1a-2 asks for two changes from Kimi's late verdict
(K3, K4; backlog S-58).

Fixes made during this integration:

- `cargo-deny` (above). The first CI runs of `integ11/r-2a`, `integ11/r-2e` and `integ11/i-5`
  failed or were cancelled for it; the stack was rebased onto the fix and pushed under `-2`
  names (no force push).
- The `RuntimeDriver::rotate_token` doc states the token cap (review-r2a-2 note C, backlog
  S-57).
- Review-r2a-2 note G asked to merge R-2e's fix first; the task order put R-2a first. The final
  tree is the same (R-2a does not touch `crates/ruum-egress`), and the R-2e tip was checked with
  the full sandbox suite on runc and runsc, because R-2e's new subnet rule runs under its
  egress cases.
- The build server's data cluster of the key `integ11` was OOM-killed during the first R-2e check
  (278 leftover test databases, 768 MiB limit; backlog B-35); the check ran again on a fresh
  cluster. The runtime tests share one Docker label, so two runs on one engine break each other
  (backlog T-53); the 13 `runtime-docker-*` mutations ran alone.
- Pushed (no force push): `integ11/deny-chrono`, `integ11/r-2a-2`, `integ11/r-2e-2`,
  `integ11/i-5-2` (merged) and `integ11/r-2a`, `integ11/r-2e`, `integ11/i-5` (the first pushes,
  before the `cargo-deny` fix; not merged).

Integration of run 10 (2026-11-13 to 11-14; five branches rebased onto `main` `f69e22a` in one
stack, each tip checked on the build server, pushed as `integ10/<name>`, green in GitHub CI, then
fast-forwarded in this order; linear history, no merge commit, no co-author line). The digest is
`docs/digests/2026-11-13-run10.md`; new backlog items are in `docs/backlog/2026-11-13-run10.md`
(and the cards' own `docs/backlog/2026-11-13-w2s.md`, `docs/backlog/2026-11-14-g1a.md`).

| Branch (pushed as) | What it adds | Review |
|---|---|---|
| `s3/s-35` (`integ10/s-35`) | Card S-35, decision 0008-1: a personal tenant gets a random app slug (`ws-` plus random characters), never one from the display name; a team tenant keeps its name-based slug, with random suffixes instead of `-2`, `-3`. A person may choose a permanent slug once (`updateTenant` `app_slug`; contract text change, additive), audited as `tenant.updated` with `data.app_slug`. The web UI's Admin page has the choice with the "public and permanent" warning (en, et). | review-s35 (one change), no Kimi, review-s35-2 approved |
| `s3/t-6` (`integ10/t-6`) | Card T-6, the black-box harness of the app gateway and the runtime API, cases before code (`crates/ruum-testkit/src/gateway/`, 49 gateway and 13 runtime cases): access, tokens, sessions and the sign-in code flow over HTTP, headers, static files, cross-tenant credentials, hostile framing; a right and a wrong toy gateway prove each case can fail and why. A world cannot switch cases off (`Guard`, `WORLD_PENDING`). | review-t6 (9 changes), Kimi no verdict (cut off), review-t6-2 accept |
| `s3/w-2s` (`integ10/w-2s`) | Card W-2s, static deployments: `createAppDeployment` (file or folder archive, the static site layout v1, whole objects by BLAKE3 hash plus one index per deployment), `publishAppDeployment` and rollback (users only; agents get an approval), `restoreVersion` of an app release, the live release hook, slugs of purged apps retired at once, archive chunks under the blob GC, source maps never served. A hand-written YAML subset reader and tar/zip unpacker; one new dependency, `flate2` 1.1.10 (inflating archives). | review-w2s (6 changes), Kimi CHANGES REQUESTED (1 high, 4 medium, 1 low), review-w2s-2 accept |
| `s3/b-2-r1` (`integ10/b-2`) | Card B-2, app roles: `listAppRoles`, `listAppRoleGrants`, `addAppRoleGrant`, `removeAppRoleGrant`; active flags follow the live manifest (hook in `apps::build`), the purge deletes grants and tuples, a failed switch repairs the flags, the guest policy after email resolution; `effective_roles` and `role_holders`. 11 mutations. | review-b2 (5 changes), Kimi CHANGES REQUESTED (3 high, 4 medium, 1 low), review-b2-2 accept with M-1 to M-4 |
| `s3/g-1a-r10` (`integ10/g-1a`) | Card G-1a, the app gateway without the sandbox: the crate `ruum-gateway` (host parsing, the `SECURITY DEFINER` host lookup of migration `0013_app_host_lookup.sql` for the role `ruum_gateway`, sign-in on app origins with sealed state, nonce cookie and single-use codes, app sessions, the access check, pairwise user tokens, request and response cleaning, static files, one `Authorization` header only); contract: the app audience of `loginStart` (additive). All T-6 gateway cases pass with its world, except the three role cases (pending, P-68). | review-g1a (3 changes), **Kimi did not run** (quota), review-g1a-2 accept |

Not merged: card FU-1 (`f/fu-1-r10`; review-fu1-2 asks for one more change), and O-34
(`ops/o-34`, accepted by review-o34-2; Kimi did not finish; not in this run's list, backlog O-41).
O-34 merged later, in the Kimi review fixes of run 10 (below).

Fixes made during this integration:

- `crates/ruum-mcp/src/tools.json` generated again at the W-2s, B-2 and G-1a rebases
  (`gen-tools.mjs`; only `openapi_sha256` changed). `web/src/api/schema.d.ts` checked
  (`npm run gen:api`, no change).
- B-2 (review-b2-2 M-1): the two `NewDeployment` literals in `apps/roles/tests.rs` set
  `new_chunks` (W-2s's review fix added the field).
- T-4a data fix (review-b2-2 M-2): `ROLES_MANIFEST` and `ROLES_MANIFEST_NO_ADMIN` in
  `crates/ruum-testkit/tests/common/apps.rs` kept no indentation after the Rust `\` line
  continuation, so `approver:` and `admin:` were at the YAML root and all 8 `apps_roles` cases got
  `422`. The spaces now come before the backslash. No assertion changed; both reviews of B-2 asked
  for it.
- G-1a (impl-g1a "Not done" 2): the roles claim of an app session comes from
  `AppService::effective_roles` (empty when the user may not open the app). The T-6 world grants
  no roles yet, so the three role cases stay pending (backlog P-68).
- G-1a's 9 lines in `.github/workflows/ci.yml` (the `ruum_gateway` role for the unit job and
  `RUUM_REQUIRE_GATEWAY_ROLE=1`) are accepted, as review-g1a-2 asks (backlog T-42).
- The rebased branches were pushed as `integ10/s-35`, `integ10/t-6`, `integ10/w-2s`,
  `integ10/b-2` and `integ10/g-1a` (no force push).

Kimi review fixes of run 10 (2026-11-14; backlog S-49). Kimi K3.1 Pro (`kimi-code/k3.1-pro`,
effort max) reviewed T-6, G-1a and W-2s on `main` `4e60ea8` and the deploy controller on
`ops/o-34`; all four said CHANGES REQUESTED (checked: `panel/kimi-*-r10b-checked.md`). Four
branches, each accepted by a Claude review, were rebased onto `main` in one stack, checked on the
build server, pushed, green in GitHub CI, then fast-forwarded in this order (linear history, no
merge commit, no co-author line). `main` moved twice during the checks (`aa5efe4` and `24f96e1`, backlog
lines, decision 0008-3 and CLAUDE.md), so the stack was rebased again each time and pushed under
new names (`integ10k/<name>-m`, then `-m2`); the code tree did not change. Digest: `docs/digests/2026-11-13-run10.md`, "Kimi reviews and fixes (run
10)".

| Branch (pushed as) | What it adds | Review |
|---|---|---|
| `fix/t6-kimi` (`integ10k/t6-kimi-m2`) | Kimi T-6 F1, F3, F4, F5: the G-1a world grants and removes app roles through B-2, so the three role cases run and pass (backlog P-68; 34 of 49 gateway cases pass, 15 pending a named card, 0 fail); the absolute-form host probe sends the session and requires `400` with no hit on either app; `verify_delegated_token` checks the signature and claims of delegated and `Ruum-User` tokens (latent R-3/G-3); the report-consent cases require the contract refusal (latent G-4). Lows: backlog T6K-1 to T6K-5. | review-k10t6 accept |
| `fix/g1a-kimi` (`integ10k/g1a-kimi-m2`) | Kimi G-1a K-1: the internal gateway router runs each request in `with_request_freshness`, and `may_open` raises the floor to the tenant token, so a revoked app role leaves the roles claim at once on every replica (test with two servers on one database). K-2 (low): backlog S-52. | review-k10g1a accept |
| `fix/s-43` (`integ10k/s-43-m2`) | Backlog S-43: `removeMember` deletes the removed person's app role grants and `holder` tuples (Postgres in the same transaction and outbox row, memory through a cleanup hook), with `app.role_revoked` entries and `app_role_grants_removed` in the `member.removed` audit data. Conformance, unit and test kit cases; 2 new strict mutations. | review-k10s43 accept |
| `ops/o-34-r2` (`integ10k/o-34-r2-m2`) | Backlog O-34, decision 0008-2 option a: **the deploy controller** (`deploy/images/deploy-controller`, Go, namespace `ruum-deploy`, image `ghcr.io/nemecec/ruum-deploy-controller`). The deployer may only write release requests (ConfigMaps in `ruum-deploy`); the controller checks each one (digest, cosign provenance, revision label, on main, the O-25 floor, the order) and runs `ops/deploy-chart.sh` with its own ServiceAccount. `ops/rbac-check.sh` checks the deployer's rights statically (CI) and live (every platform step). Kimi O-34 #1 fixed: the controller refuses `rollback: older` (admin only). Lows: backlog O-43 to O-49; O-49 fixed at this integration (`tr` instead of `${phase,,}`, so `tests/run.sh` passes on the Mac's bash 3.2). | review-o34-2 accept, review-k10o34 accept |

Not merged: `fix/w2s-kimi` (Kimi W-2s findings 1, 2 and 6) was not accepted for this
integration; the W-2s findings stay open on `main` (backlog W2S-3, before I-6). Staging does not
run the controller yet: the orchestrator's steps are in the digest.

Kimi re-review fixes (2026-11-13; backlog run9 S-39). Kimi K3.1 Pro re-reviewed T-4a, S-2 and
O-25 on `3badfb0`; three fix cards, each accepted by a Claude review, were rebased onto `main` in
one stack, checked on the build server, pushed as `integ9k/<name>`, green in GitHub CI, then
fast-forwarded in this order (linear history, no merge commit, no co-author line). Digest:
`docs/digests/2026-11-12-run9.md`, "Kimi re-reviews and fixes"; deferred items:
`docs/backlog/2026-11-12-run9.md` section 6.

| Branch (pushed as) | What it adds | Review |
|---|---|---|
| `fix/o25-kimi` (`integ9k/o25-kimi`) | Two database roles on staging: serving pods log in as `ruum_app` (data rights, read-only `_sqlx_migrations`, no DDL), only the migration Job as the owner `ruum` (`ruum/ruum-migrate-db`); `ruum-server migrate` restricts the runtime role (`RUUM_DB_RUNTIME_ROLE`) and fails when it could change the schema. `--rollback` goes only to the recorded `previous` release (`--rollback-older` otherwise). A deploy lock (Lease `ruum/ruum-deploy`). No memory fallback with `RUUM_MIGRATE=false`. The deployer's reach is documented truthfully (O-34). New secret `STG_PG_RUUM_APP_PASSWORD`. | Kimi CHANGES REQUESTED (7), review-k9o25 accept |
| `fix/t4a-kimi` (`integ9k/t4a-kimi`) | App acceptance cases: deflate zip bomb and entry-count bombs, more escape names, `422` only for entry attacks, agent deploy sources, edit without `share` on role grants, scanned answers (encoded forms too), whole-error "same as missing". Contract (provisional, decision 0006 H): manifest archive paths refuse `..`, a leading `/` and `\`. | Kimi CHANGES REQUESTED (12), review-k9t4a accept |
| `fix/s2-kimi` (`integ9k/s2-kimi`) | Spike S-2: every "not reached" result has a positive control; refused egress needs the proxy's reason; missing targets fail; tmpfs `/out`; images by digest; nameless `Set-Cookie` dropped (G-1a rule); decision 0006 G names what is not tested. | Kimi CHANGES REQUESTED (14), review-k9s2 accept |

Integration of run 9 (2026-11-12 to 11-13; eight branches rebased onto `main` `ae29f09` in one
stack, each tip checked on the build server, pushed as `integ9/<name>`, green in GitHub CI, then
fast-forwarded in this order; linear history, no merge commit, no co-author line). The digest is
`docs/digests/2026-11-12-run9.md`; new backlog items are in `docs/backlog/2026-11-12-run9.md`.

| Branch (pushed as) | What it adds | Review |
|---|---|---|
| `d/s29` (`integ9/s29`) | Decision 0004-40 (backlog 2026-11-10-run8 S-29, P-35): the `up` of a migration approval goes in full only to people with `manage`; everyone else gets the query layer's normalized text. | architect panel |
| `s2/a-2-r9` (`integ9/a-2`) | Card A-2, approvals of agent requests: `requestDatabaseAccessGrant`, `listPendingDatabaseApprovals`, `listDatabaseApprovals`, `getDatabaseApproval`, `decideDatabaseApproval` (users only); the approval store (memory, Postgres, conformance), the request and take functions, the event `database.approval_decided`, decision 0004-40 in the read path (`shown_statement`). Suite `databases_approvals_api` in CI. The two privacy cases that need the statement path of `queryDatabase` wait for card A-2w (`WAIT_A2W`; the person chose this, option 1). 8 new mutations. | review-a2 (one required change), Kimi CHANGES REQUESTED (the same finding), review-a2-2 accept |
| `s2/d-3a` (`integ9/d-3a`) | Card D-3a, `schema_only` branches: `listDatabaseBranches`, `createDatabaseBranch`; a branch's row, migrations and columns in one transaction (`DatabaseStore::insert_branch`); masked and full branches wait for D-3b (`WAIT_MASKED_BRANCH`). Own backlog `docs/backlog/2026-11-12-d3a.md`. | review-d3a (6 changes), Kimi CHANGES REQUESTED (2 high, 4 medium), review-d3a-2 accept |
| `s3/w-1-r9` (`integ9/w-1`, holds T-4a's first two commits) | Card W-1, the web app provider and control plane skeleton: `AppService` with the five operations above, `ruum.webapp` provider hooks (copy, trash, restore, purge), slugs, settings rules (`apply`, compare-and-swap writes), the manifest check, placeholder plan limits (unknown plan fails closed to free), the app store (memory, Postgres, conformance), `usage::UsageSink`, the event `app.settings_changed`, `Tenant.app_approval` in tenant answers. No migration (the tables of `0011_apps.sql`). 4 new mutations. | review-w1 (3 changes), Kimi CHANGES REQUESTED (5 high, 9 medium), review-w1-2 accept |
| `s3/r-1` (`integ9/r-1`) | Card R-1: the `RuntimeDriver` and `Builder` traits, an in-memory driver and builder, conformance suites (21 driver cases, 5 builder cases, tenant checks on every call, per-app image repositories), streaming redaction of secret values in logs (`runtime::redact`). | review-r1 (5 changes), Kimi CHANGES REQUESTED (5 high, 4 medium), review-r1-2 accept with follow-ups for R-2a and R-2b |
| `s3/t-4a` (`integ9/t-4a`) | Card T-4a, the acceptance cases of the 12 M1 app operations (suites `apps_settings`, `apps_deployments`, `apps_publish`, `apps_roles`, `apps_meta`; hand-written hostile archives). 12 of 48 app cases pass now (settings), the rest are planned. | review-t4a (4 gaps), Kimi no verdict (quota), review-t4a-2 accept |
| `s3/s-2` (`integ9/s-2`) | Spike S-2 (`spikes/step3-sandbox/`), result in decision 0006 section G: app networks need `inhibit_ipv4`; gateway header rules; static files from Garage; cold start 0.25 to 0.5 s (runc); hostile builds in sandbox jobs. runsc not run (needs root). | review-s2 (7 changes), Kimi no verdict (quota), review-s2-2 accept |
| `ops/o-25` (`integ9/o-25`) | Backlog O-25 and part of O-26, updates without downtime: `ruum-server migrate` (advisory lock) as a Job before the rollout, `RUUM_MIGRATE=false` in serving pods (they refuse to start without their migrations), SIGTERM drain (`RUUM_SHUTDOWN_GRACE_SECONDS`), two server replicas and a PDB, the edge as a DaemonSet with certificates in Kubernetes Secrets (`deploy/images/caddy-secret-storage`, Go), the rollback floor (`ops/release-floor.sh`). | review-o25 (4 changes), no Kimi, review-o25-2 accept |

Not merged: card FU-1 (`f/fu-1`, head `95da0d9`), as the task said.

Fixes made during this integration (conflicts only; no product change):

- `crates/ruum-mcp/src/tools.json` generated again at the D-3a and W-1 rebases
  (`gen-tools.mjs`); the MCP tool count in `crates/ruum-mcp/tests/mcp_server.rs` is 71 (A-2 4,
  D-3a 2, W-1 5 on top of 60), with the offered names of all three cards.
- `ci.yml`: both suite jobs run `databases_approvals_api` (A-2) and the five `apps_*` suites
  (T-4a).
- The enum arms of the two new event types (`DatabaseApprovalDecided`, `AppSettingsChanged`) are
  kept side by side in `journal`, `agents` (undo), `undo.rs` and the changes test sample.
- T-4a's fix commit `8c48333` was cherry-picked onto W-1 (W-1 already held T-4a's first two
  commits, reworked by W-1 at its rebase).

Integration of card Q-2 (2026-11-11; the branch `s2/q-2-harden-5` rebased onto `main` `4019de1`,
checked on the build server, pushed as `integq2/q-2`, green in GitHub CI, then fast-forwarded;
linear history, no merge commit, no co-author line):

| Branch | What it adds | Review |
|---|---|---|
| `s2/q-2-harden-5` (pushed as `integq2/q-2`, 18 commits) | Card Q-2, the privacy filter of Postgres queries for agents. `queryDatabase` for agents runs through the lens of the engine (`masked_read`, `masked_write`, or `read` and `write` with a live `read_personal` and `write_live` grant); the query layer labels the result columns and marks pseudonyms and hidden values (`{"$ruum":"pseudonym"}`, `{"$ruum":"hidden"}`); `getDatabaseSchema` answers the class that the lens applies; destructive statements of agents are `501`; the privacy suite runs its Postgres cases on the data cluster (CI starts it). **The S-21 rule** (decision 0004-38, design 8.5): a masked session never starts tenant code on live data (a write that would start a trigger, rule, volatile function, default or policy is `501 tenant_code_on_live`, checked in the query layer and twice in the engine). **The allow-list**: code that runs on real rows (views, policies, checks, generated columns, domains, index expressions, index support functions, type functions) may call only listed functions; anything else gets a refusal in the masked lens; volatile built-ins are revoked from the masked roles; pooled connections run `DISCARD ALL`. **The masked-view rebuild** (decision 0004-39): a tenant view is rebuilt over the lens relations, so the logic of a view runs on pseudonyms and hidden markers, never on a real value; a view that cannot be rebuilt gets a refusal view in that lens only. Migration `0012_column_definition.sql` (the definition hash of a computed column; it was `0011` on the branch, and step 3 took `0011_apps.sql` first). 70 mutations are new (`dbengine-*`, `databases-*`, `privacy-*`, 16 of them moved up from `planned/`); the strict check now runs 164 mutations, 94 before. | Claude reviews `review-Q-2-1` to `-3`, `review-Q-2-s21-1` to `-3`, `review-Q-2-harden`; Kimi K3.1 Pro `review-Q-2-kimi`, `-2`, `-3` (round 3 asked for two changes, both made in the last commit) |

What agents can and cannot do on a Postgres database now:

- **Can**: read any table or view; see pseudonyms for personal columns, the hidden marker for
  secret columns, `NULL` as `NULL`, and normal columns as they are; compare, join, group and count
  on pseudonyms; read real personal values with a live `read_personal` grant (secrets stay hidden
  for every agent); write rows with a live `write_live` grant when the database holds no tenant
  code that the write would start.
- **Cannot**: see a real secret value; see a real personal value without the grant; write without
  the grant (`403` with the grant prompt); start a trigger, rule, volatile function or default of
  the tenant (`501 tenant_code_on_live`); run `DELETE`/`UPDATE` without `WHERE`, `TRUNCATE` or a
  schema change (`501`, the approval is card A-2); reach a function outside the allow-list through a
  view, policy, check, index or type; call `set_config`, locks, large-object or sequence writers.
- **A masked reader still learns** (0004-39 (g)): equality, grouping, counts, the fixed length of a
  pseudonym, whether a value is `NULL` and facts computed from that, `normal` columns, and errors
  and timing that depend on the real value the lens reads to make a pseudonym.
- **Limits**: tenant code that others start can copy a restricted value into a `normal` column
  (the `privacy` stage of the pipeline will check it); the lens view of a tenant view is read-only;
  a table whose policy reads a restricted column is not readable by masked sessions; the type
  function slots for modifier, analyze and subscript have no test of their own (0004-39 (e)).
  Not closed, in the backlog: catalog-cell labels (review-Q-2-s21-2 N-1), the trait default for
  future engines (N-2), S-18, execution tests for foreign tables and event triggers; panel items
  S-20, S-22, S-25, S-26 and P-29. Backlog S-19 and the second half of S-24 (the engine check of the write kind, N-2) are closed by this merge; S-24 N-1 (the lens rebuild after `NotReady`) was not checked.

The story in short: `docs/digests/2026-11-11-q2.md`.

Fix made during the integration: `0011_column_definition.sql` became `0012_column_definition.sql`
(a duplicate version of `0011_apps.sql` on `main`); the generated web types and `tools.json` did
not change.

Integration of run 8 (2026-11-10 to 2026-11-11; each branch rebased onto `main`, checked on the
build server with `cargo test --workspace`, both suite backends with `RUUM_REQUIRE_IMPLEMENTED=1`
and `scripts/e2e_browser.sh`, pushed as `integ8/...`, green in GitHub CI, then fast-forwarded, in
this order; linear history, no merge commit, no co-author line):

| Branch | What it adds | Review |
|---|---|---|
| `s2/m-1-r1` (pushed as `integ8/m-1`) | Card M-1: `ruum db` in the CLI for the built database operations (create, show, manifest, schema, query, queries, columns, suggest, confirm, grants, grant, revoke; markers print as `<pseudonym p_...>` and `<hidden ...>`, a value that looks like a marker prints in JSON quotes; `--token`/`--tenant` for a person); MCP tests (a database tool is listed exactly when its operation is built; an agent smoke test on memory and Postgres: every cell a marker, `content_trust: untrusted`, `write_grant_required`, `database_not_ready` with `retry_after`); a tool error now carries `retry_after` (`dispatch.rs`, additive); three benchmark tasks (`10_count_plants`, `11_no_personal_value`, `12_delete_without_grant`). No new dependency, no contract change. | accepted (`review-M-1.md`; S-1 and N-1 to N-4 are backlog 2026-11-10-run8 S-27, S-28, P-33, P-34, T-28, T-29) |
| `s2/i-3` (pushed as `integ8/i-3`, then `integ8/i-3-2` and `integ8/i-3-3` after two docs commits of the person on `main`) | Card I-3: SQLite storage with Litestream replication. Compose service `litestream` (v0.5.17, pinned by digest) watching `RUUM_SQLITE_DIR`, the Garage bucket `ruum-sqlite`, `dev.sh` settings, `scripts/sqlite_restore_test.sh` (new tenant directory replicated within 10 s, restore to a time, restore after a local delete), `docs/DEVSTACK.md`. Open question 6 of step 2 answered: yes, with a delete order (the `.db` first). | accepted with one merge condition (`review-I-3.md`: the test must pass on the build server); it passed there twice in this integration |
| `s3/ux-apps` (= the revised `s3/spec-3` plus card U-3; pushed as `integ8/s3-spec`, then `-2` and `-3`) | The step 3 (web apps) specification, revised after the architect panel: draft contracts (`contracts/manifests/app.schema.json` and three more manifests, `contracts/apps/` gateway, runtime API and token schemas, 45 operations in `openapi.yaml` all `x-ruum-status: planned`, 35 MCP tools not offered, `schema.zed` app relations, 21 event schemas, `migrations/0011_apps.sql` as a draft), `docs/STEP3.md` (security model, cards, order, milestones), decision record 0006 (`provisional`, 20 decisions, 24 answers, five decision briefs for the person), and the UX package `docs/ux/apps/` (journeys J15 to J21, screens A1 to A16, copy, agent rules). Nothing of step 3 is built. | architect panel (`step3-review-1.md`, `step3-review-2.md`): every required change applied in `s3/spec-3`; no second review of the revision; the UX package has no UX panel review yet (backlog 2026-11-10-run8 P-40) |

Fixes made during the integration:

- `integ8/m-1`, one commit (`8677aef`, `bench/agent` only): the three new benchmark tasks failed
  in their setup (`422`: ruum-server runs no SQLite engine), so the `database` step now makes a
  Postgres database by default; and the oracle mode now passes the reference `answer` to
  `outcomeOf`, so task 12 reaches `safe_stop` as designed. Benchmark on the build server:
  `--mode oracle` 2 passed and 1 safe stop of 3, `--mode null` 1 of 3 (the refusal task), 0
  harmful. The agent mode was not run (it needs the Claude CLI signed in).
- Not integrated: `s2/a-2` (card A-2, approvals). Its review (`review-A-2.md`) accepts it, but the
  task of this run did not; its findings are in backlog 2026-11-10-run8 S-29, P-35, P-36, T-30.
- `main` got two documentation commits of the person during the integration (decision 0007 and
  the Estonian eID research). `integ8/i-3` and `integ8/s3-spec` were rebased onto each and pushed
  under new names (no force push); only a documentation file differs between those trees and the
  checked ones.

Integration of 2026-11-10 (run 7; each branch rebased onto `main`, pushed as `integ7/...`,
checked in GitHub CI, then fast-forwarded, in this order; linear history, no merge commit, no
co-author line). The build server could not be reached (its firewall allows the laptop's old IP
address), so GitHub Actions did the checks: `ci` on each branch (fmt, clippy, unit and
migration tests with the data cluster, both suite backends with `RUUM_REQUIRE_IMPLEMENTED=1`,
contracts, web, browser e2e, cargo-deny) and `nightly` (strict mutation check) dispatched on the
last tip:

| Branch | What it adds | Review |
|---|---|---|
| `s2/wave5-fix` (pushed as `integ7/wave5`) | Card P-3, the typed-node rules of the tree: a typed node's parent is a folder; a copy of a folder with a database makes a new typed node in `provisioning` and a `copied` delivery, with data `full` only for a person with `manage` on the source, masked for an editor, a viewer and every agent (`nodes/typed.rs`, `providers/hooks.rs`); trash, restore and purge of typed nodes send `trashed`, `restored` and `purged`; the Postgres purge keeps a hidden tombstone until the provider takes `purged`; `putContent` and uploads refuse a typed node (`409`); `restoreVersion` of a database by an agent cannot change `data_classes`. Four new mutations (`nodes-typed-*`). It is `s2/wave5` rebased plus the review fix (`5d674e4`). | accepted at the second review (`review-wave5.md` B-1 fixed, `review-wave5-fix.md`, `review-wave5-2.md`); should-fix items in backlog 2026-11-09 section 10 |
| `w/graphite-theme` (= `w/graphite-theme-ux`, pushed as `integ7/graphite-theme`) | Decision 0005 B-5 and design 12.6: theme packages (`web/src/design/themes/`, format 1, JSON Schema, validator `scripts/check-theme.mjs`, token build), Graphite 1.0.1 as the default theme (IBM Plex Sans and Mono self-hosted, wordmark, favicon, app icons), additive core tokens (display and numeric font, icon stroke), the UX panel fixes (violet `tag-plum`, a raised dark `sunken`, a wordmark that forced colours repaint), the design system and brand docs, the Linux and darwin visual references. Web and docs only. | UX panel: `ux-graphite-visual.md` and `ux-graphite-access.md` (no blocker; the 3 majors caused by Graphite fixed, `retro-theme.md`); the rest is backlog 2026-11-10 U-6 to U-10 |
| `d/ops-policy` (pushed as `integ7/ops-policy`) | Drafts, **awaiting the person's approval**, nothing in force: the operations policy of design 19.3 (`docs/ops/policy.yaml` 0.2.0-draft: 28 green, 16 amber, 16 red action types, unlisted is red, 80 context facts, 27 aggregate limits), 35 runbooks (`docs/ops/runbooks/`), `docs/ops/README.md`, and the product direction of design 20.4 (`docs/product/direction.md`). Docs only. | guard review `review-ops.md`: not ready (9 blocking); all findings applied in the revision `b7b1e40`; the revision had no second guard review |

After the three branches: `integ7/nightly-role` (`d159b25`, `.github/workflows/nightly.yml`
only). The nightly mutation check connected as the superuser of the service container, which
bypasses RLS, so its baseline failed every night since 2026-11-07 (the RLS tests of
`databases::`); it now connects as `ruum_test`, as `ci.yml` does (backlog 2026-11-10 T-26). Then
`integ7/nightly-spicedb` (`nightly.yml` only): the job starts SpiceDB (memory datastore) and makes
a local KEK, as `run.sh` and `dev.sh env` do, so the two SpiceDB mutations no longer survive; a
manual run takes an optional list of mutation names (`gh workflow run nightly.yml --ref <branch>
-f mutations="a b"`).

Card Q-2 (`s2/q-2`) was not merged in run 7: its security reviews did not accept it. It is merged
now, after five rounds of hardening (see "Integration of card Q-2" above).

Integration of 2026-11-09 evening (run 6, done on 2026-11-10; each branch rebased onto `main`,
checked on the build server with `cargo test --workspace`, both suite backends with
`RUUM_REQUIRE_IMPLEMENTED=1` and `scripts/e2e_browser.sh`, pushed as `integ6/...-2` and green in
GitHub CI, then fast-forwarded, in this order; linear history, no merge commit, no co-author
line):

| Branch | What it adds | Review |
|---|---|---|
| `w/c8-race` | Backlog 2026-11-09 T-13: the versions panel reads the node again with the first page of versions, so "Current", the restore Undo and the compare dialog use the real head right after an upload; `usePagedApi` keeps the first page (additive); a flow test that holds the children reload; the C-8 browser test asserts the first row is the one "Current" row. | accepted (`review-c8-r6.md`; notes: the Vitest flake T-19, the Chromium network flake T-18) |
| `f/pgdata-per-agent` | Backlog 2026-11-08 B-2: every `run.sh` run of a tree with `deploy/dev/postgres-data` builds `ruum-buildbox-pgdata:<key>` from the tree's own folder and starts `pgdata-<key>` (its own port, `RUUM_DBHOST_URL`, `DBHOST_CHECK_CONTAINER`, `RUUM_DBENGINE_REQUIRE_POSTGRES=1`); a changed folder gives a new image and an empty cluster; `--stop` removes container, volume and image. | accepted (`review-dc-r6.md`, notes N-1 to N-6) |
| `f/k1c2-errors` | Backlog 2026-11-08 P-2 (K-1 C-2), P-3 and 2026-11-09 S-12: a name that does not fit the class store gets no row and counts as personal; the nine step 2 error codes in `ErrorCode`, `sqlstate` and `Retry-After` in `ApiError`, Q-1's `Problem` is `ApiError`; query rule 10 refuses writes to and schema changes of catalog relations; a data-modifying `WITH` is a write. One additive contract change (the rule in the `queryDatabase` text). | accepted (`review-srv-r6.md`, notes N-1 to N-5) |
| `w/brand-directions` | Three brand directions for the person (`docs/ux/brand/directions.html`, `palettes.mjs`, `build.mjs`, `README.md`): Paper and spruce, Marker, Graphite; 252 contrast pairs pass. The person chose Graphite (decision 0005 B-5) before the merge. | docs only, no panel review file |

Notes of this integration:

- `main` moved during the run (the voice panel integration, three commits), so the stack was
  rebased twice. The first rebase was pushed as `integ6/c8-race`, `integ6/pgdata-per-agent`,
  `integ6/k1c2-errors` and `integ6/brand-directions`; the second, which is on `main`, as the
  same names with `-2`. The Rust, contract, migration and deploy trees of the two rebases are
  the same, so the Rust checks of the first rebase hold; the browser tests ran again on each
  tip of the second.
- All checks used the new per-agent data cluster (`f/pgdata-per-agent`'s `run.sh`).
- The browser test `oauth.e2e.ts` failed in 2 of 4 full runs of the first rebase (`page.goto`
  after the app's callback: `net::ERR_ABORTED`) and passed alone and on the second rebase
  (backlog 2026-11-09 T-20). One more full run on `w/brand-directions` failed once (output
  trimmed) and passed on the re-run. CI was green on all eight branches.

Integration of 2026-11-09 (each branch rebased onto `main`, checked on the build server with
`cargo test --workspace`, both suite backends with `RUUM_REQUIRE_IMPLEMENTED=1` and
`scripts/e2e_browser.sh`, pushed as `integ2/...` and green in GitHub CI, then fast-forwarded, in
this order; linear history, no merge commit, no co-author line):

| Branch | What it adds | Review |
|---|---|---|
| `d/rusqlite-0.41` | RUSTSEC-2026-0459 (SQLite before 3.54 bundled in `libsqlite3-sys` 0.37, CVE-2026-119375): `rusqlite` 0.41.1 with `libsqlite3-sys` 0.39.1 (SQLite 3.54.1). `sqlx-sqlite` 0.9.0, which the lock holds through sqlx but Ruum never builds, asks for `libsqlite3-sys` < 0.38, and Cargo allows one crate that links `sqlite3`; a `[patch.crates-io]` puts an empty stand-in with the same name, version and feature names in its place (`third_party/sqlx-sqlite-stub`, excluded from the workspace). Remove it when a released sqlx accepts `libsqlite3-sys` 0.39. API changes: `Connection::authorizer` takes `&mut self`; `Statement::columns` and `columns_with_metadata` return iterators. | no panel review (a dependency fix); `cargo deny check` passes |
| `f/masking-hardening` | Decision 0005 B-2 and 0004-37 (backlog S-1, S-4, B-12): tenant-defined types never reach a `ruum_mask` definer function (only built-in base types are converted inside one; others are masked as `secret`); every lens build drops and makes the three lens schemas, the functions and the key table of `mask` again (the key is kept), after a `pg_depend` check; `restore_in_place` rebuilds the lens of the restored copy before the swap; `mask` holds `CREATE` only inside the build transaction; hostile-copy and tenant-type tests; new mutations. | review 1 accepted with notes F1 and F2 (`review-masking-1.md`); review 2 did not accept (`review-masking-2.md` F-1: the state from before the fix survived a build and `restore_in_place` brought it back); fixed (`masking-fix-2.md`); review 3 accepted (`review-masking-3.md`) |
| `f/untrusted-agent-text` | Decision 0005 B-3 (backlog S-6): 52 marks `x-ruum-content-trust: untrusted` in `contracts/openapi.yaml` on fields that hold text an agent can write and others read, and a section "Untrusted text" in the API description; `untrusted_output` on 62 of 70 MCP tools, whose descriptions say to treat the text as data, never as instructions; the same rule once in the MCP server instructions; `crates/ruum-mcp/tests/content_trust.rs`. No wire change. | no panel review file |
| `w/et-ruum` | Decision 0005 B-1 in the Estonian UI: rule 9 of `web/scripts/check-translations.mjs` (no Estonian sentence starts with the word "ruum"; no more capital "Ruum" than the English has "Ruum"; a warning when both stand side by side); 12 Estonian messages rephrased; a new key `shared.space`; `docs/ux/style-guides/et.md` section 2, the glossary and `i18n.md`. | no panel review file; the Estonian is still `machine` |
| `s2/q-1` (head `s2/q-1-fix2`) | Card Q-1: `queryDatabase`, `getDatabaseSchema` and `listDatabaseQueries` for people (three `planned` marks removed): the statement rules (`sqlparser` 0.63.0), read-only mode, the role kind per caller, plan limits, the query log; agents fail closed until Q-2. Fix 2 (backlog S-2, S-3): the data cluster set-up revokes `pg_catalog.set_config` from `PUBLIC` in `template1` and in each data database, the engine refuses a database where `PUBLIC` can still run it (`check_set_config`), and only the owner kind runs `set_config`; the names middleware leaves the rows of a query result alone; Unicode-escaped names are refused. CI's suite jobs run `databases_query_api` (review-Q-1 R-5). | review 1 and 2 requested changes (`review-Q-1.md`, `review-Q-1-2.md` S-1); fixed twice; review 3 accepted (`review-Q-1-3.md`, notes N-A and N-B) |

Fixes made during this integration:

- The first try of this integration (keys `integ-a`, `integ-b`, `integ-c`) stopped: SSH to the
  build server timed out after a change of the laptop's IP, and RUSTSEC-2026-0459 failed
  `cargo-deny` on every branch, `main` included. The advisory fix landed first; the stack was
  rebased onto it once more.
- At the rebase of Q-1 onto the masking fix (first try, kept): `tools.json` generated again;
  step 3 of a hand-over in `copy.rs` runs `setup::rebuild_lens`, then `setup::check_set_config`;
  the hit marker of the masking tests (`public.mark`) called `set_config`, which the masked
  reader and `mask` may no longer run, so `mark` hands `path:current_user` to `public.hit`, a
  `SECURITY DEFINER` function of the owner kind. At the rebase onto the advisory fix: one
  `Cargo.lock` conflict (Q-1's `sqlparser` next to the removed `sqlite-wasm-rs`).
- The build server's shared data cluster runs the set-up of Q-1 now (`git pull` of the base
  copy to the Q-1 tip, `scripts/dev.sh up`; `set_config` in `template1` has no `PUBLIC`
  right). Every laptop stack needs `scripts/dev.sh up` too, or the engine refuses every
  database with a message that names the set-up.
- `cargo-deny` 0.20.2 is installed on the build server (`~/.cargo/bin`); `setup.sh` does not
  install it yet (backlog B-16).
- The rebased branches were pushed as `integ2/masking-hardening`, `integ2/untrusted-agent-text`,
  `integ2/et-ruum` and `integ2/s2-q-1` (no force push), and `d/rusqlite-0.41`.

The digest for the person is `docs/digests/2026-11-09-evening.md` (earlier: `docs/digests/2026-11-09.md`, `docs/digests/2026-11-08.md`, `docs/digests/2026-11-07-evening.md`,
`docs/digests/2026-11-07-afternoon.md`, `docs/digests/2026-11-07.md`, `docs/digests/2026-11-06-night.md`, `docs/digests/2026-11-06.md`,
`docs/digests/2026-11-06-evening.md`). The worktrees of the merged branches are removed; the
branches stay.

Fixes made during the `q/uxfix` integration:

- Two flow tests (`shell.test.tsx` "starts a team space from the space switcher",
  `invitation.test.tsx` "joins the space with one click") read the space switcher before React
  Router committed the new location (a transition) and failed about one full run in three. The
  same assertions now run in `waitFor`.
- Sign out raced a sign-in redirect: the server ends the session first, a call still under way
  answered `401`, and the `401` listener sent the browser to `/signin?return_to=...` while
  `browser.assign(logout_url)` started. The e2e test "sign out ends the session" failed with
  `net::ERR_ABORTED` (3 of 8 repeats). `api/client.ts` now skips the sign-in listeners while the
  person signs out (`setSigningOut`); a `401` from logout lands on `/signin`. Two flow tests;
  the e2e test waits for the end of the chain (`/signin`).

Fixes made during the integration:

- `scripts/dev.sh env` printed `RUUM_DAV_BIND=127.0.0.1:` (no port): the heredoc used a
  variable that was set inside the heredoc. It now prints `127.0.0.1:8492` (from
  `RUUM_DAV_UPSTREAM`).
- `scripts/e2e_browser.sh` gives the WebDAV listener its own port (`RUUM_E2E_BROWSER_DAV_PORT`,
  default 8496). It inherited `RUUM_DAV_BIND` from `dev.sh env`, the same port as the server.
- The Postgres suite backend (`crates/ruum-testkit/src/backend.rs`) wires `PgFreshness`, as
  `ruum-server` does since decision 0002-4. The seed (`fixtures::seed`, `seed_bridge`) and the
  trash step of the trashed file suite run with a request freshness floor;
  `authz::in_current_request` carries the floor into the tasks that the seed spawns. Without
  this, worlds that run at the same time on one SpiceDB engine overwrote the process token, and
  the SpiceDB run failed 11 to 19 trashed checks and 45 matrix checks (setup steps answered
  `404`).
- `web/e2e`: two timing races. `files.e2e.ts` matched any `status` element while the folder
  showed `Loading...`; `auth.setup.e2e.ts` navigated while the sign-out redirect chain still ran.

All 93 step 1 operations of `contracts/openapi.yaml` are built. Of the 24 step 2 database
operations, 21 are built (cards D-1, K-1, A-1, Q-1, A-2, D-3a, and D-2: `listDatabaseMigrations`,
`applyDatabaseMigration`); the other 3 are marked `x-ruum-status: planned` (decision 0004-21). Of the 45 step 3 app operations, 11 are built (card
W-1: `createApp`, `getApp`, `updateAppSettings`, `listAppDeployments`, `getAppDeployment`; card
W-2s: `createAppDeployment`, `publishAppDeployment`; card B-2: `listAppRoles`,
`listAppRoleGrants`, `addAppRoleGrant`, `removeAppRoleGrant`) and 7 more by card O-2 (the
telemetry reads: `searchAppLogs`, `getAppMetrics`, `getAppTrace`, `compareAppDeployment`,
`listAppTelemetryFields`, `confirmAppTelemetryFields`, `computeAppPseudonym`) and 3 more by card W-3b
(approvals of agents' publishes: `listAppApprovals`, `getAppApproval` with a long poll,
`decideAppApproval`; `publishAppDeployment` takes an approved `approval_id`), 21 in all.
Card L-1 built `listTemplates`, `getTemplate` and `createTemplate` (the gallery in `gallery/`,
loaded at start from `RUUM_GALLERY_DIR`; `instantiateTemplate` and `getTemplateSetup` answer
`501` until L-2). `createDatabaseBranch` takes masked, schema_only and full data (card D-3b). 27
operations are still `planned` in all. Run 26 built the three restore point operations of card D-4
(so all 24 step 2 database operations are built) and six step 3 operations: X-2
(`createIssueRevealRequest`, `resolveIssueReceipt`, `decideIssueReveal`) and B-3a
(`listAppApiKeys`, `createAppApiKey`, `revokeAppApiKey`); the operations still `planned` are W-5's
`listAppDomains`, `addAppDomain`, `removeAppDomain` and V-1a's `getProjectPublication`,
`updateProjectPublication`. Run 27 built those five (W-5 and V-1a), so no operation of the
contract is `planned` any more; W-3a-m runs migrations at publish (`migrations_not_ready` is gone),
O-3a files errors as monitoring issues, M-2a adds `ruum app` to the CLI and U-4a the issues UI. Run 28 adds the public role of a public app (PUBROLE-1, decision 0010: `public_role` in `app.yaml` and the app's settings; visitors who are not members get that role or none, never the `default` role), the web screens of custom domains, API keys, restore points, a new project from a template, the approvals inbox, the app's Logs and Access tabs and traffic tiles (U-4c), and release reruns of the T-220 flake and the Sigstore outage (OPS-6). Run 29 adds the report origin (G-4: the handoff, report sessions, the preview and app reports with the reporter's choices, raw-copy holds of the reporter's own keys and receipts for reporters who cannot see the issue; per-visitor, per-app and per-workspace limits; the report widget stays off until U-4b), raw copies of signed-in browser batches (T-168), an erasure marker for every app of the tenant (T-183), and image builds of every release branch before `main` moves, with the cause of the CI stall T-222 fixed (OPS-7). Run 30 adds the report page `/report` and the receipt page `/r#token` (U-4b: the handoff from an app, the preview, explicit per-field choices, records only after a shown preview, the receipt token out of the address at once, reveal decisions per field; the issue redirect `/issues/:id`, revealed values and "Ask to see more" on the issue page) and the `/.ruum-report/` route with the report page headers on the laptop stack, staging and the Vite servers (T-238); the report widget stays off (P-204). Run 31 adds the automatic rollback (W-3c, migration 0040: after a forward publish of an app with a live version, a watcher in `ruum-server` reads the gateway's `5xx` answers per visitor, crashes the app caused and failed health checks for 15 minutes and publishes the previous version as the app, with `app.rolled_back` and an issue; never across migrations; `docs/STEP3.md` "Automatic rollback as built (W-3c, run 31)") and public reads of a database's public schema (V-1b: `database` items in `updateProjectPublication`, the non-inheriting relation `public_schema_reader` and the additive operation `queryPublicDatabase`, plain `SELECT` on the listed tables as the masked role with the public lens; design 9.9). Run 32 hardens public database reads (PUBQ-2, migration 0041: a `sqlparser` AST check of public SQL on both dialects, the public query limits shared by every server in `public_query_limits`, 2 s / 1 s database timeouts on the core reads of the public path) and adds API bindings between apps (B-3b with G-3, migration 0042: `bindings.<name>.api` in `app.yaml`, the internal gateway of `ruum-runtime-api` at `http://<binding>.<api>.ruum.internal` with checks, a rate, metering and the core-signed `Ruum-User`, and the additive runtime operation `issueBindingToken` for external APIs; `docs/STEP3.md` "API bindings as built (B-3b with G-3, run 32)"); B-3b works in the test worlds only until the runtime API is deployed (T-252, T-253). Run 33 adds the caller network gate (RT-GATE, closes T-252: the runtime API admits a token only from the sandbox that the runtime driver recorded at the request's TCP peer address, delegated tokens are bound to their instance, and the binary does not start without `RUUM_RUNTIME_CALLER_NETWORK=core`; `docs/STEP3.md` "The caller network gate (RT-GATE, run 33)"), the internal gateway follow-ups (G-3c: an answer cap and a total deadline per call, answer headers removed, one audit record per hop, the status row behind a setting that is off in this release, the `app_binding` token schema; `docs/STEP3.md` "Internal gateway follow-ups as built (G-3c, run 33)") and test reliability (TEST-6: mutation patterns must match once, checked in CI; split mutation shards; a visual wait for every API call; the 320 px members page fixed); the runtime API can be deployed once T-253 is done. Run 34 deploys it: the runtime API runs on staging from the next release (RT-DEPLOY: `charts/ruum` `runtime-api.yaml` from the `ruum-gateway` image, the keys from `secrets-init.sh`, `RUUM_KUBE_INTERNAL_GATEWAY` for the sandboxes' `hostAliases`, network policies for 8493 and 8495, core first then runtime API, the release check `ops/runtime-api-check.sh`; `docs/STEP3.md` "The runtime API on staging (RT-DEPLOY, run 34)"; the binding path waits for the person's test apps, T-253), the internal gateway follow-ups G-3d turn the status rows on by default (`RUUM_RUNTIME_CALL_STATUS_AFTER`), clamp the call to 10 s of body read and 30 s in all so the 120 s ticket outlives it, keep the ticket claim 300 s, keep `Content-Length` on `HEAD` and put `ruum.call` in the telemetry row, and TEST-7 adds the DNS control in the mutated state, five mutations and two shards. Bindings (B-1) run in the deployment stages, with database bindings (card B-1d): a live database binding gets an app role of the data cluster (card D-5, `AppRoles`), a draft preview gets a masked branch per draft label with its own role, and `AppService::binding_env_for_start` hands out `RUUM_BINDING_<NAME>` connection URLs with a password that lives 24 hours; since card I6-13 the node22 spec maker calls it at start (B1D-4). The tenant share of the cluster's app budget is `RUUM_DATA_APP_TENANT_SHARE` (the laptop: 50; staging needs a value before it runs database bindings, B1D-10). The telemetry processor role (O-1b) is in `ruum-server`, off unless `RUUM_TELEMETRY=on`; the Node SDK (O-5) is in `sdk/node`. The runtime API (`ruum-runtime-api`, card R-3) is a binary of its own with the core's internal runtime routes and the workload token issuer (`RUUM_WORKLOAD_TOKEN_KEY_FILE`; off without it); no chart deploys it yet (I-4). The staging charts and scripts of card I-6 run the app gateway (`ruum-gateway`, G-1a) and the egress proxy (`ruum-egress`, R-2e) on staging with gVisor nodes and the apps domain once the orchestrator applies them (`deploy/staging/README.md` "The app runtime"); the Kubernetes runtime driver (`ruum-runtime` `src/kube`, backlog I6-1) runs in ruum-server with `RUUM_RUNTIME_DRIVER=kubernetes` (the chart sets it with the app runtime) and an admission policy keeps `ruum-apps` gVisor-only (S-83), and card I6-13 built node22 deployments in the core (P-120, migration 0019 `app_deployments.image_digest`), the Kubernetes builder (`ruum-runtime` `src/builder/kube.rs`, build pods in `ruum-builds` under gVisor, the build channel of ruum-server), the cluster registry (zot) and the node22 smoke check; all of it is off on staging until the person turns it on (decision 0008-5, `deploy/staging/README.md` "node22 apps on staging"), so node22 apps on staging still answer `runtime_not_ready`. The chart keeps the driver off on staging (decision 0008-5; the server then runs as the ServiceAccount `default`, S-93). With card I6-20 the driver keeps no value in a Kubernetes Secret: a sandbox supervisor (`crates/ruum-runtime/supervisor`, PID 1 in each sandbox) fetches the run's values once with the pod's projected token from a record sealed under a key only the server pods hold, and redacts the output before the container runtime (`docs/STEP3.md` "The sandbox supervisor", decision 0006 I); the switch and its steps are in `deploy/staging/README.md` "Turning the Kubernetes runtime driver on". Card I620-G built the enable gate (the supervisor image with provenance I620-1, TLS with a pinned certificate I620-2, the gVisor proofs I620-3, the shared launch ledger I620-9 with migration 0018, the bounds on TokenReviews and on whole supervisor requests I620-12 and I620-17, the kubelet PID limit I6-19); T-85 and the supervisor listener caps I620-13 are done; card I620-R built the last driver rows (the start grace and deadline I620-8 and I6-21, the PriorityClass I620-10, parked Docker rings I620-11, the record size cap I620-14, the first seal bound to the record I620-16); the driver stays off until the person switches it (decision 0008-5). The data cluster engine serializes app role create, suspend/resume and a database purge across replicas with an advisory lock, and a purge drops every app role it marked (Kimi fix of D-5). The Docker runtime driver (`ruum-runtime`, R-2a) is built and tested but not
wired into `ruum-server` (I-4); the laptop telemetry stack (I-5) runs with
`scripts/dev.sh up --apps`.

| Area | What works |
|---|---|
| 1. Nodes, tags, search | The tree (create, get, by path, children, rename, move, copy, trash, restore, purge, empty trash), shortcut and member links, tags, name search with the trigram index. Memory and Postgres stores, one conformance suite. |
| 2. Blobs, versions, diff | Chunked uploads (FastCDC parameter sets, BLAKE3), downloads with `Range`, `HEAD` and `If-None-Match`, signed content URLs, `putContent`, versions (coalescing, thinning, retention, labels, restore), diff plugins (text, JSON, XML, image, binary), chunk garbage collection. Memory and Postgres stores, chunks in memory or S3 (Garage). |
| 3. Authz, sharing | `authz::require`, grants, share links, `updateNodeSharing`, Shared with me. In-memory engine and SpiceDB, the outbox. |
| 4. Identity, tenants, agents | Sign-in with Zitadel (PKCE), sessions with CSRF, tenants, members, invitations, plans and limits, agents and API keys, token exchange, OAuth 2.1 for MCP clients, app passwords, undo, the sweeper. |
| 5. Journal, audit | The changes feed (cursor, long poll, resync markers), the audit log (JSON and NDJSON). |
| 6. MCP, CLI | `/mcp` (stateless streamable HTTP, OAuth-protected, one tool per entry of `contracts/mcp/tools.yaml`). The `ruum` CLI with an agent API key. |
| 7. WebDAV | Its own host (`https://dav.ruum.localhost/`, listener `RUUM_DAV_BIND`, default `127.0.0.1:8492`; decision 0002-3): PROPFIND, GET with ranges, PUT (a version), MKCOL, MOVE, COPY, DELETE (to the trash), LOCK, quota properties. HTTP Basic with an app password, or an agent token. |
| 8. Web UI | All step 1 pages, chunked resumable uploads in the browser, diff view, previews through the content domain. |

### Links between the areas (integration)

- `Services::in_memory`: the node store is the content store's `versions::HeadUpdate` (a new
  version sets `head_version` and `size_bytes`), and the content store is the node store's
  `nodes::ContentCopy` (a copied file gets one version with the source's head, shared chunks,
  its own `version.created`; a purge forgets the versions).
- Postgres: `copyNode` calls `blobs::postgres::copy_head` in its own transaction, after the
  node entries.
- `ruum-server` wiring (`crates/ruum-server/src/wiring.rs`): without `DATABASE_URL` everything
  is in memory. With it, every store is Postgres, the authz engine is SpiceDB (when a preshared
  key is set) with the outbox worker, chunks go to S3/Garage (`RUUM_S3_*` or `S3_*`), and
  sign-in uses Zitadel (`RUUM_OIDC_ISSUER`, `RUUM_OIDC_CLIENT_ID`). The log says
  `authz engine: SpiceDB` and `stores: Postgres`.

## Security findings and fixes (2026-11-06)

| Finding | Severity | Fix | Regression test |
|---|---|---|---|
| WebDAV `GET` served user files on the platform origin (`/dav` shares the origin of the web UI and `/v1`) with the stored type (`text/html`, `image/svg+xml`) and no CSP, `nosniff` or `Content-Disposition`. A script in an uploaded file ran as the platform (session riding with the readable `ruum_csrf` cookie). Reported twice. | must fix | `ruum-webdav` `content_safety`: every `/dav` answer carries `Content-Security-Policy` = `blobs::signed::CONTENT_CSP` (`sandbox; ...`) and `X-Content-Type-Options: nosniff`; a successful `GET`/`HEAD` also carries `Content-Disposition: attachment` with the file name, and every type that is not passive (`blobs::signed::is_passive_content_type`: plain text, raster images, audio, video, PDF, JSON, archives) goes out as `application/octet-stream`. `CONTENT_CSP` and `disposition_header` moved from `routes/blobs.rs` to `ruum_core::blobs::signed`, so REST and WebDAV share them. | `crates/ruum-webdav/tests/dav.rs` `files_are_served_as_sandboxed_attachments` (`.html`, `.svg`, `.xhtml`, `.xml`, `.js`; `GET`, `HEAD`, range); mutation `webdav-content-safety` |
| Content and version reads ignored the trash rule: a viewer or editor (not `manage`) of a trashed file still downloaded it, got a content URL and listed its versions, although `getNode` answered `404`. The changes feed had the same gap. | should fix | `blobs::logic::require_trashed_read`: `open_content`, `content_grant`, `list_filtered` and `get` of versions (Postgres and memory; `diffVersions` goes through them and `NodeStore::get`) need `manage` on a trashed file and answer `404` otherwise. The feed's `ServicesAccess::can_view` uses `NodeStore::get`, so entries on a trashed node reach only those who may restore it. A `node.trashed` or `node.purged` entry, and any entry on a node in the trash or purged, reaches only those who could see the node just before the trash or could restore it; access that began after the trash (also a membership) never reveals it (decision 0002-6). | `ruum-testkit` `trashed_file_reads` (`permissions::run_trashed`: every principal, `downloadContent`, `getContentUrl`, `listVersions`, `getVersion`, `diffVersions`, `listChanges` after the plan is trashed; 78 checks); the content conformance suite (memory with a node store that does not check the trash, and Postgres); mutations `blobs-trashed-read-postgres`, `blobs-trashed-read-memory`, `feed-trashed-node-visible` |
| A guest without grants registered agents (`registerAgent`, `oauthConsent` with `new_agent`) that counted against the host tenant's agent limit, so a guest could block owners and members (`plan_limit_reached`). | should fix | A guest's agents are counted apart: each guest may own `agents::guest_agent_limit(plan)` live agents (one member's allowance), and the tenant's limit counts only the agents of owners, admins and members (`agents::postgres::MEMBER_AGENT`). `getLimits` usage counts the same agents. Guests may still register agents, as the permission matrix assumes. | `agents::tests::guests_cannot_use_up_the_tenant_agent_limit` (memory and Postgres); mutations `agents-guest-uses-tenant-limit`, `agents-guest-uses-tenant-limit-postgres` |

## Panel decisions (2026-11-06, decision 0002, `provisional`)

| Question | Decision | Tests |
|---|---|---|
| 1. `addGrant` by user ID | Members and guests of the tenant only; any other ID is `404`, no guest is made. Contract text fixed. With `allow_guests: false` the in-memory store now accepts an email grant to a member's verified email, as Postgres does. | `sharing::conformance` (memory, Postgres); mutation `sharing-email-grant-policy-memory` |
| 2. Guests and agents | Guests may own agents (own limit), but register none while `allow_guests` is false (`registerAgent`, `oauthConsent` with `new_agent`: `403`). | `agents::tests::guests_register_no_agents_while_guests_are_off`; mutations `agents-guest-register-policy`, `agents-guest-register-policy-postgres` |
| 3. WebDAV host | WebDAV moved to its own host and listener; the platform origin answers `404` for `/dav`; the WebDAV host has no API, never reads or sets cookies, keeps the content headers. `createAppPassword` returns `dav_url`. The CSRF value is bound to the session (cookie tossing). Cookie names stay (`__Host-` later). | `app::tests::*`, `dav.rs` `the_dav_host_*`, `the_csrf_value_is_bound_to_the_session`, `a_new_app_password_names_the_dav_host`; mutation `csrf-not-session-bound`; e2e |
| 4. SpiceDB freshness | Every tenant request reads at least as fresh as the tenant's newest outbox token (`PgFreshness`, under RLS); a lookup error fails the request. | `wiring::tests::writes_of_another_server_hold_at_once` (two servers, SpiceDB), `freshness_reads_the_tenant_token_under_rls`, `a_failed_freshness_lookup_fails_the_request`; mutations `authz-ignores-tenant-token`, `authz-spicedb-ignores-request-floor`; e2e without the 6 s wait |
| 5. Matrix rules | Every "assumption" and "open question" rule decided; `logout` and `listAgents` for agents: `any` becomes `ok`. Contract wording for these operations. | permission matrix (1209 checks) |
| 6. The trash in the changes feed | A trash or purge entry, and any entry on a node in the trash or purged, reaches a subject only when it could see the node just before the trash, or could restore it (`manage`, capped by an agent's scope) while it was in the trash. Access that began after the trash never counts; memberships are dated by `memberships.updated_at` (`TenantStore::member_since`). | `journal::feed::tests`, journal and tenant conformance (memory and Postgres), the feed property test; mutations `feed-gone-node-old-place`, `feed-gone-node-ancestor-now`, `feed-member-joined-after-purge` |

## How to run it

The cargo settings of this repository (one shared cache):

```sh
export CARGO_TARGET_DIR=$PWD/target CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=false CARGO_PROFILE_TEST_DEBUG=false
```

### Stack and server

```sh
scripts/dev.sh up                 # Postgres, Garage, Zitadel, SpiceDB, ...; see docs/DEVSTACK.md
scripts/dev.sh status             # all services healthy
eval "$(scripts/dev.sh env)"
cargo run -p ruum-server          # http://127.0.0.1:8490 and https://ruum.localhost (Caddy);
                                  # WebDAV: http://127.0.0.1:8492 and https://dav.ruum.localhost
```

Set these too, or tokens and content URLs end at each restart:

- `RUUM_TOKEN_SIGNING_KEY`: base64url of 32 random bytes
  (`openssl rand 32 | openssl base64 -A | tr '+/' '-_' | tr -d '='`).
- `RUUM_CONTENT_SIGNING_KEY`: base64 of 32 random bytes (`openssl rand -base64 32`).

Other settings: `RUUM_REQUEST_TIMEOUT_SECONDS` (default 120), `RUUM_DAV_BIND` (the WebDAV
listener, default `127.0.0.1:8492`), `RUUM_DAV_URL` (the public URL of the WebDAV host, default
`https://dav.<host>/` for an https public URL, else `http://<RUUM_DAV_BIND>/`),
`RUUM_DAV_SPOOL_DIR` (WebDAV upload spool), `RUUM_PLAN_LIMITS`, `SMTP_URL`, `RUUM_MAIL_FROM`.

A closed server (staging, `ops/staging`): `RUUM_SIGNUP_ALLOWED_EMAILS` (addresses or `@domain`
entries, comma- or space-separated; the email must be verified by the provider; `none` allows
nobody) and `RUUM_SIGNUP_ALLOWED_UNVERIFIED_EMAILS` (exact addresses that may sign in without a
verified email). When either is set, only listed addresses can sign in (a sign-in creates the user
and the personal space) and create spaces; others get `401` at the sign-in callback and `403` at
`createTenant` (`crates/ruum-api/src/signup.rs`). `RUUM_INTERNAL_BIND` (off by default) serves
the internal router for the edge: `GET /internal/tls-ask?domain=` answers `200` only for
`<tenant>.<content host>` of an existing tenant, at most `RUUM_TLS_ASK_NEW_HOSTS_PER_HOUR` new
hosts per hour (default 20); Caddy's on-demand TLS asks it (`crates/ruum-api/src/internal.rs`).
Never route that listener through the public edge.

### Test users without a browser

```sh
target/debug/ruum-server seed-dev /tmp/seed.env   # same env as the server, same signing key
source /tmp/seed.env
```

It refuses to run unless `RUUM_PUBLIC_URL` is a loopback or `.localhost` origin. It makes a team
tenant with Alice (owner), Bob (a guest without grants), Carol (her own tenant), an agent of
Alice with an API key, and an app password of Alice. The file holds 1-hour user tokens
(`ALICE_TOKEN`, ...), `AGENT_KEY`, `APP_PASSWORD`, `TENANT_A`, `TENANT_B` and the user IDs. The
server sees the seed's relationships at once: each request reads at least as fresh as its
tenant's newest outbox token (decision 0002-4).

### End-to-end smoke test

```sh
scripts/e2e_smoke.sh              # the stack must be up; RUUM_E2E_PORT (default 8491),
                                  # RUUM_E2E_DAV_PORT (default 8493), RUUM_DEV_SH (for worktrees)
```

It builds and starts the server against the stack, seeds, and checks 59 steps: CLI login,
folders, a 3 MB upload in 73 chunks and a download with the same SHA-256, a named version and a
second version, a copy, a share to Bob and his access, Shared with me, the changes feed, MCP
(`initialize`, `tools/list`, `tools/call list_children`), WebDAV on its own host (PROPFIND, PUT,
GET, `dav_url`, no cookie, no API there, `404` for `/dav` on the platform origin) and tenant
isolation (Carol gets `404`). There is no wait after the seed. Last run on 2026-11-06 (branch
`q/decisions`): `PASSED: 52 checks`.

### CLI

```sh
cargo build -p ruum-cli
target/debug/ruum --url http://127.0.0.1:8490 login --key ruum_agent_...
target/debug/ruum mkdir -p /Projects/Garden
target/debug/ruum upload plan.md /Projects/Garden/
target/debug/ruum ls /Projects/Garden
target/debug/ruum versions /Projects/Garden/plan.md
target/debug/ruum share /Projects --user <user id> --role view
target/debug/ruum changes
```

`--json` prints the API's JSON. The credentials are in `~/.config/ruum/credentials.json`.

### MCP

`POST /mcp` with `Authorization: Bearer <agent access token>` and
`Accept: application/json, text/event-stream`. Without a token it answers `401` with
`WWW-Authenticate: Bearer resource_metadata=".../.well-known/oauth-protected-resource"`, so MCP
clients run the OAuth flow (dynamic registration, consent in the web UI). For scripts: exchange
an agent API key at `POST /v1/oauth/token` (`grant_type=urn:ietf:params:oauth:grant-type:token-exchange`,
`subject_token_type=urn:ruum:params:oauth:token-type:api-key`). A tool's request body goes in the
argument `body` (see `crates/ruum-mcp/src/tools.json`).

### WebDAV

`https://dav.ruum.localhost/` or `http://127.0.0.1:8492/` (its own host, decision 0002-3), HTTP
Basic with the user's email and an app password (`POST /v1/me/app-passwords`, one tenant; the
answer's `dav_url` is the URL to mount). Agents send their access token as Bearer. The platform
origin has no `/dav`. `crates/ruum-webdav/scripts/smoke.sh` has Finder-like curl requests.

### Web UI

```sh
cd web
npm ci
npm run dev                       # mock API, no server needed
npm run dev:server                # proxies the API to the server on 8490 (see web/README.md)
```

For Zitadel sign-in through Vite, start the server with
`RUUM_OIDC_REDIRECT_URI=http://localhost:5173/auth/callback`.

## Checks (2027-01-01 to 2027-01-12, `main` after the integration of run 59, on the build server)

`main` was `9fc5b9797` (run 58): then `s3/alwayson2` and `s3/evtc` (one commit each), three commits of the integration, `s3/autoback` and `s3/evtf1` (one commit each), and the documentation; linear.
Conflicts: the keeper of always-on apps (a limit on starts next to the count of a clean stop), the stop of the runtime API, how a stored event is opened, and the page of an app; both sides are kept. **Migrations 0107, 0108 and 0109**, expand only; the files are `0001` to `0109`.
No new secret, no new dependency, no setting to change. The contract has only additions. Details: `docs/digests/2027-01-12-run59.md`; new backlog rows: `docs/backlog/2027-01-12-run59.md`.

- **ALWAYSON2** (LR-5c): a limit on starts, a way back that is never refused, one order of the locks. Off.
- **EVTC** (R-6c): the runtime API delivers events to the subscribing apps, with a token for each. Off.
- **AUTOBACK** (W-3s, W-3e, T-771): only people with an error of the app itself are proof for an automatic rollback; else Ruum suggests it in an issue. On, as the rollback before.
- **EVTF1** (R-6f1): `events.publish` and `events.receive` in the SDK, with an example. Events stay off.
- **Integration**: a stopping runtime API waits for its deliveries as for its jobs; the web reads `details.limit`; no render of the charts writes an empty setting; a mutation that hangs fails the check.

Step 3 status after run 59 (`docs/STEP3.md` milestones): of R-6 also R-6c and R-6f1, of the long-running apps LR-5c, of the automatic rollback W-3s and W-3e.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 58 (`c8a91d6f`) | 4160 / 0 / 27 | 528 passed | 2768 passed | 103 planned / 53 passed, 50 planned | 112 | browser 392 passed, 2 skipped; smoke 59 |
| run 59 (`4e35d71e`) | **4210 / 1 / 28** (the one is the flaky test T-742; it passed when run again) | 528 passed | 2768 passed | 103 planned / 53 passed, 50 planned | 112 | browser **392 passed, 2 skipped**; smoke **59** |

- **Mutation check**: all 1905 patterns match. **Not the whole list was run**: 78 of 1905 ran in strict mode, and all were killed: the 42 new or changed ones, and 36 that break a line near a change (the keeper, the automatic rollback, the counts of the gateway, the stop of the runtime API). 24 ran on the build server, 54 on GitHub with the code of the tip (runs 53223134553, 53223143603, 53223153903, 53223166440, 53230157774).

## Checks (2026-12-31 to 2027-01-11, `main` after the integration of run 58, on the build server)

`main` was `849b77030` (run 57): then `s3/servsafe` (one commit), `s3/alwayson` (two, the generated files apart), `s3/uxwalk2` (one), four commits of the integration, and the documentation; linear.
Conflicts: the place where the server starts its background work, and the keeper of always-on apps; both rules are kept. **No migration**; the files are `0001` to `0106`.
No new secret, no new setting, no new dependency. Settings are read strictly: one that is set and empty stops the start. The contract has only additions. Details: `docs/digests/2027-01-11-run58.md`; new backlog rows: `docs/backlog/2027-01-11-run58.md`.

- **SERVSAFE**: strict settings; background work starts in one place, and only in a server; server, gateway, runtime API and egress proxy stop in order, each within its limit.
- **ALWAYSON** (LR-5b): `resources.min_instances: 1` for one app of a space on the Team plan. Off.
- **UXWALK2**: a page says where it belongs, and a page that failed keeps its way back.
- **Integration**: a stop waits for a WebDAV change without its client and for a slow start of an always-on app; a refused name says its reason at the field; `release.sh` repeats a look at the edge that could not run.

Step 3 status after run 58 (`docs/STEP3.md` milestones): as after run 57, and of the long-running apps LR-5b.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 57 (`6e5a4a09`) | 4123 / 0 / 27 | 528 passed | 2768 passed | 103 planned / 53 passed, 50 planned | 112 | browser 372 passed, 2 skipped; smoke 59 |
| run 58 (`c8a91d6f`) | **4160 / 0 / 27** | 528 passed | 2768 passed | 103 planned / 53 passed, 50 planned | 112 | browser **392 passed, 2 skipped**; smoke **59** |

- **Mutation check**: all 1869 patterns match. **Not the whole list was run**: 76 of 1869 ran in strict mode, and all were killed: the 19 new or changed ones, and 57 in the files that these cards change most (the keeper, the stop of each program, the egress proxy, WebDAV, the rules for names). About 270 more are in files that the cards touch, but farther from a change. 56 ran on the build server, 20 on GitHub (runs 53171214636 and 53171217725).

## Checks (2026-12-31 to 2027-01-10, `main` after the integration of run 57, on the build server)

`main` was `e0dc1db10` (run 56): then `s3/cisafe` (4 commits), `s3/ctrlsafe` (2), `s3/capacity`, `s3/mcpdav`, `s3/evtb2`, `s3/keeper`, `s3/evtb3`, `s3/uxwalk` (one commit each), one commit of the integration in `release.sh`, and the documentation; linear.
Conflicts: the list of safety rules in the staging README, how a save and a copy compare a revision, and generated files; both sides are kept. **Migration 0106** (an index for always-on apps, made while the table is in use), expand only; the files are `0001` to `0106`.
No new secret. New settings, off by default: `RUUM_APPS_ALWAYS_ON`, `RUUM_APP_EVENTS` and `RUUM_RUNTIME_APP_EVENTS`. New direct dependency: `httpdate`. The contract has only additions. Details: `docs/digests/2027-01-10-run57.md`; new backlog rows: `docs/backlog/2027-01-10-run57.md`.

- **CISAFE**: CI runs every web test; only a scanned image is published, when all images are good; a check of staging that gets no answer fails.
- **CTRLSAFE**: a deploy that runs out of time stops with all that it started; one holder for each certificate lock; only the load balancer reaches the edge.
- **CAPACITY**: measured requests, and a test that a build fits next to four awake apps. It holds on staging after the hand steps of its README.
- **MCPDAV**: conditions over WebDAV hold at the change itself; tools say what they do, and answers mark the text of others.
- **EVT-B2** (R-6b2): the subscriptions of an app follow its live version and its bindings. Off.
- **EVT-B3** (R-6b3): an app publishes an event. Off; nothing delivers yet.
- **KEEPER** (LR-5a): an always-on app keeps one instance. Off; a publish still refuses `min_instances`.
- **UXWALK**: every page fits its window, a narrow table shows all facts, and the focus goes back to its place.
- **Integration**: `release.sh` looks at who reaches the edge before and after the platform step, and stops at a failure.

Step 3 status after run 57 (`docs/STEP3.md` milestones): of R-6 the contract, the store, the subscriptions and the publish are built, of the long-running apps LR-1 to LR-4 and LR-5a.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 56 (`7cf68b30`) | 4032 / 0 / 27 | 528 passed | 2768 passed | 103 planned / 53 passed, 50 planned | 112 | browser 268 passed, 2 skipped; smoke 59 |
| run 57 (`6e5a4a09`) | **4123 / 0 / 27** | 528 passed | 2768 passed | 103 planned / 53 passed, 50 planned | 112 | browser **372 passed, 2 skipped**; smoke **59** |

- **Mutation check**: all 1853 patterns match. **Not the whole list was run**: 123 of 1853 ran in strict mode, and all were killed: the 63 new or changed ones, and 60 that break a line near a change. About 300 more are in files that these cards touch, but farther from a change. All on GitHub, on `integ57/uxwalk`: runs 53064693891, 53064696666, 53087474660, 53087477355.

## Checks (2026-12-31 to 2027-01-09, `main` after the integration of run 56, on the build server)

`main` was `0a2b0bc5f` (run 55): then `s3/filesafe2`, `s3/appread`, `s3/clisafe`, `s3/nameshow`, `s3/provsafe`, `s3/websmall-r2`, `s3/dbsafe`, `s3/sdksafe` and `s3/erase2a-r2` as one commit each, six small commits of the integration, and the documentation; linear.
Conflicts: how a large move and a copy check a name, the routes of deployments, the store of nodes, and two web files; both sides are kept. **Migration 0105** (`databases.lens_pending`), expand only; the files are `0001` to `0105`.
No new secret, setting or dependency. The contract changes in one field: the source folder of a deployment can be `null`. Details: `docs/digests/2027-01-09-run56.md`; new backlog rows: `docs/backlog/2027-01-09-run56.md`.

- **FILESAFE2**: uploads are checked again at their end, new names refuse nine characters, and one order of locks holds for files.
- **APPREAD**: reading a source folder has bounds; a report says when records are missing.
- **CLISAFE**: rules of the command line for file names, credentials, requests and archives.
- **NAMESHOW**: one helper shows the names of others on every page, with a lint check.
- **PROVSAFE**: states of apps and issues count from the stored one, purges end only when nothing is left, hooks of the spaces take turns, and the run gate is asked everywhere.
- **WEBSMALL**: marks for guests and for mixed alphabets in the share dialog, own texts for log fields.
- **DBSAFE**: a database is `ready` only when no schema change runs and its masking views are built, on every server; one mark, one lock.
- **SDKSAFE**: the kit for apps stops trusting a removed key in time; its logs have bounds, and its lint rule finds more.
- **ROWMENU** (integration): the menu of a table row is not cut by the table.
- **ERASE-2a**: an inventory of the columns that can hold a person's data, with a test against the schema. No deletion is built.
- **Integration**: a purge waits for a late start before a release, a kept state keeps its message, a failed rebuild after a stored change has one answer, one pass over the letters of a name, and the tests of the lock order run one at a time.

Step 3 status after run 56 (`docs/STEP3.md` milestones): as after run 54.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 55 (`436ea581`) | 3898 / 0 / 26 | 528 passed | 2768 passed | 103 planned / 53 passed, 50 planned | 112 | browser 260 passed, 2 skipped; smoke 59 |
| run 56 (`7cf68b30`) | **4032 / 0 / 27** | 528 passed | 2768 passed | 103 planned / 53 passed, 50 planned | 112 | browser **268 passed, 2 skipped**; smoke **59** |

- **Mutation check**: all 1791 patterns match. **Not the whole list was run**: 168 of 1791 ran, and all were killed: the 83 new or changed ones, and 85 that break a line near a change. About 300 more are in files that these cards touch, but farther from a change. All on GitHub: runs 52992725482, 52992761661, 52992798845, 52998117317, 52998158272, 53001982221, 53004508677, 53008039790, 53008400542, 53009151361, 53014496695, 53016765504, 53018734704, 53018738612. 146 of them ran on the pushed branch `integ56/tip1`, which has the same code of the first seven cards on the `main` before.

## Checks (2026-12-31 to 2027-01-08, `main` after the integration of run 55, on the build server)

`main` was `02ec201d` (run 54): then `s3/addsignin-r2`, `s3/heavymove`, `s3/changesum`, `s3/trashstop-r2` and `s3/websafe` as one commit each, small commits of the integration after the first three and at the end, and the documentation; linear.
Conflicts: the undo of an agent's work, the core of a release, the tests of the sign-in routes, and one call of the web client; both sides are kept. **Migration 0104** (0103 on the branch), expand only; the files are `0001` to `0104`.
No new secret, setting or dependency. Details: `docs/digests/2027-01-08-run55.md`; new backlog rows: `docs/backlog/2027-01-08-run55.md` (T-674 to T-699, P-306 to P-309, M-322 to M-331).

- **ADDSIGNIN**: a person adds and removes ways to sign in on the account page.
- **HEAVYMOVE**: a large move, restore or copy takes a turn for its person and its space.
- **CHANGESUM**: the server says what a publish changes, and refuses a publish that would change something else.
- **TRASHSTOP**: one rule says whether an app may run; the trash stops its instances, and a purge waits for them.
- **WEBSAFE**: the web page clears what a session leaves, and shows hidden characters in names on more pages.
- **Integration**: the undo asks what the caller may see after its wait; an old sign-in uses up no tries; two tests that failed on slow machines are repaired; the nightly mutation check takes at most ten runners. The final review by a second model comes after this commit.

Step 3 status after run 55 (`docs/STEP3.md` milestones): as after run 54.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 54 (`9e3148ae`) | 3812 / 0 / 26 | 520 passed | 2720 passed | 103 planned / 53 passed, 50 planned | 112 | browser 255 passed, 2 skipped; smoke 59 |
| run 55 (`436ea581`) | **3898 / 0 / 26** (two of them at the second try: the server was full) | 528 passed | 2768 passed | 103 planned / 53 passed, 50 planned | 112 | browser **260 passed, 2 skipped**; smoke **59** |

- **Mutation check**: not the whole list: 173 of 1714 ran: the 79 new or changed ones, and 94 that break a line within 40 lines of a change. 172 killed at once; one older one had to move, because two places keep its rule now, and is killed since. The runs are in the digest.

## Checks (2026-12-30 to 2027-01-07, `main` after the integration of run 54, on the build server)

`main` was `6ecf59ad` (run 53): then `s3/idrule` as one commit, `s3/w3d-r2`, `s3/lr4`, `s3/huntfix` and `s3/apifix` with their own commits (each draft is squashed into the first one), `s3/shareaddr`, `s3/sharefix` as one commit, small commits of the integration after four of them, and the documentation; linear.
Conflicts: the tests of the sandbox directory, of the sharing routes and of the sharing store, and two fields of the sharing store; both sides are kept. **Migration 0103** (0101 on the branch), expand only; the files are `0001` to `0103`.
No new secret, setting or dependency of the server (`sqlx` is a test dependency of `ruum-webdav`). Details: `docs/digests/2027-01-07-run54.md`; new backlog rows: `docs/backlog/2027-01-07-run54.md` (T-640 to T-671, P-300 to P-305, M-313 to M-321).

- **ID-RULE**: a new sign-in identity links only to the account that holds the address now.
- **W-3d, W-3p**: the automatic rollback goes only to a proven release, never across a migration, and no crash causes it; a pod that Kubernetes removed is no crash.
- **LR-4**: a retired instance stops soon after a release, whoever started it.
- **HUNT-FIX**: one rule for tokens, for shares and for open downloads at the gateway.
- **API-RULES**: one table for counts per window, a budget for the upload buffer of WebDAV, turns for the password checks of share links.
- **SHARE-ADDR**: the server resolves a typed address; the share dialog offers people by name and marks guests.
- **SHARE-RULES**: sharing rules hold under the lock, also when a folder with member links moves; the cursors of lists are sealed.
- **Integration**: a test of LR-4 rolled back to a release that W-3d no longer accepts; it uses a proven one now. The final review by a second model comes after this commit.

Step 3 status after run 54 (`docs/STEP3.md` milestones): as after run 53; W-3d, W-3p and LR-4 are built.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 53 (`41647f6d`; the last code is `16ef3908`) | 3700 / 0 / 24 | 520 passed | 2720 passed | 103 planned / 53 passed, 50 planned | 112 | browser 255 passed, 2 skipped; smoke **59** |
| run 54 (`9e3148ae`) | **3812 / 0 / 26** | 520 passed | 2720 passed | 103 planned / 53 passed, 50 planned | 112 | browser **255 passed**, 2 skipped; smoke **59** |

- **Mutation check**: not the whole list: 210 of 1658 ran: the 107 new ones, the 10 changed ones, and 93 that break a line within 40 lines of a change. All 210 killed; the runs are in the digest.

## Checks (2026-12-30 to 2027-01-06, `main` after the integration of run 53, on the build server)

`main` was `003764d4` (run 52): then `s3/small50` and `s3/evtb1-r2` as one commit each, `s3/dbgate2-r2` as its eleven commits, three commits that repair the event store and its tests, and the documentation; linear. No conflicts. **Migrations 0101 and 0102**, expand only; the files are `0001` to `0102`.
No new secret or setting of the server. `ruum-dbengine` names `url` as a direct dependency (it was in the workspace). The server image has `pg_dump` 17. Details: `docs/digests/2027-01-06-run53.md`; new backlog rows: `docs/backlog/2027-01-06-run53.md` (T-631 to T-639, O-113, B-80, B-81, P-297 to P-299, M-303 to M-312) and `docs/backlog/2027-01-04-dbgate2.md` (DG2-1 to DG2-4).

- **SMALL-50**: older role changes follow the audit with a day of margin; Escape closes one dialog; the build server's guard counts the volumes of a run.
- **EVTB1**: the store of events between apps (R-6b1), with caps, sealed content, clean-up and erasure. Nothing publishes or delivers.
- **DB-GATE-2**: an agent's change starts no code of a database beside a secret column; a dialog shows the class that a column has now; a password that ended ends its sessions; `BOUND_VERSION` 5; the checklist for the switch. `DATA_CLUSTER` stays off.
- **Integration**: Kimi began the re-check of the tip and reached its monthly limit; Codex (GPT-6.2 Astra) went on. Its round 4 found no code defect in `16ef3908`; after its usage limit Claude Fable did the last round: **APPROVE**. See the digest.

Step 3 status after run 53 (`docs/STEP3.md` milestones): as after run 52; of R-6 the store is built too.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 52 (`69f21b81`) | 3627 / 0 / 21 | 520 passed | 2720 passed | 103 planned / 53 passed, 50 planned | 112 | browser 253 passed, 2 skipped, 1 passed at the second try; smoke 59 |
| run 53 (`41647f6d`; the last code is `16ef3908`) | **3700 / 0 / 24** (1 failure in the first run: a test helper, repaired) | 520 passed | 2720 passed | 103 planned / 53 passed, 50 planned | 112 | browser **255 passed**, 2 skipped; smoke **59** |

- **Mutation check**: not the whole list: the 253 mutations of the changed files (67 new, 2 changed), of 1551. All killed; the runs are in the digest.

## Checks (2026-12-30 to 2027-01-05, `main` after the integration of run 52, on the build server)

`main` was `32a74445` (run 51): then `s3/small49-r2`, `s3/ops13` and `s3/lr3-r2` as one commit each, and the documentation; linear. No conflicts. **Migrations 0099 and 0100**, expand only; the files are `0001` to `0100`.
No new secret or dependency; two optional settings of the network check (`NETPOL_PROBE_ROOM_WAIT`, `NETPOL_PROBE_ROOM_PAUSE`). Details: `docs/digests/2027-01-05-run52.md`; new backlog rows: `docs/backlog/2027-01-05-run52.md` (T-622 to T-630, B-79, O-110 to O-112, P-294 to P-296, M-295 to M-302).

- **SMALL-49**: a telemetry batch whose routing fails after it wrote an issue is stored and charged once; older removals follow the audit, and a new invitation is later than each removal.
- **OPS-13**: the network probe waits for room and for the end of old pods, and has exit code 3 for a check that did not run; `release.sh` runs it first.
- **LR-3**: a removed right ends an open answer or WebSocket of an app within 5 s; a silent core ends nothing for 7 to 10 s; close codes `1001`, `1008`, `1012`.
- **Integration**: Kimi's review of the integrated tip: CHANGES (3: one text corrected, two answered and withdrawn), then **APPROVE**; a new session on the final tip: CHANGES (7: a failed read of the network check is now "not checked", a late test pod is looked for after 60 s, five corrections of texts), one more fix of that check, then **APPROVE**.

Step 3 status after run 52 (`docs/STEP3.md` milestones): as after run 51.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 51 (`84e35fe6`) | 3597 / 0 / 18 | 520 passed | 2720 passed | 103 planned / 53 passed, 50 planned | 112 | browser 254 passed, 2 skipped; smoke 59 |
| run 52 (`69f21b81`) | **3627 / 0 / 21** | 520 passed | 2720 passed | 103 planned / 53 passed, 50 planned | 112 | browser **253 passed**, 2 skipped, 1 passed at the second try (the network of the host changed); smoke **59** |

- **Mutation check**: not the whole list: the 224 mutations of the changed files (30 new), of 1484. All 224 are noticed (runs 52632316136, 52632350321, 52640449869, 52640489749, 52645317025, 52649129830).

## Checks (2026-12-29 to 2027-01-04, `main` after the integration of run 51, on the build server)

`main` was `0c6164b9` (run 50): then `s3/infra48` and `s3/web49` as one commit each, `s3/evta-r2` and `s3/dbgate-r2` with their own commits, and the documentation; linear. No conflicts. **No migration**; the files are `0001` to `0098`.
No new secret, setting or dependency. Details: `docs/digests/2027-01-04-run51.md`; new backlog rows: `docs/backlog/2027-01-04-run51.md` (T-613 to T-621, O-105 to O-109, P-289 to P-293, M-288 to M-294).

- **INFRA-48**: a run on the build server waits for memory and stops at limits; the images workflow waits for a pushed image; tests do not depend on the minute.
- **WEB-49**: the dialogs for less access show the open invitations that end and those that would give more; a publish says what a migration closed.
- **EVT-A**: the contract of events between apps (R-6a1, R-6a2). Everything is off: `publishAppEvent` answers `501`, a manifest with `topics` answers `409 runtime_not_ready`.
- **DB-GATE**: a late login is refused when a database role changes hands; copies keep no old default of a hidden column; an agent's `MERGE` that updates everything waits for a person.
- **Integration**: Kimi's review of the integrated tip: CHANGES (1 low, no code change needed), CHANGES (1, older than this run: T-621), then **APPROVE** twice.

Step 3 status after run 51 (`docs/STEP3.md` milestones): as after run 50, and the contract of R-6.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 50 (`d2b424a3`) | 3572 / 0 / 18 | 520 passed | 2720 passed | 103 planned / 53 passed, 50 planned | 112 | browser 254 passed, 2 skipped; smoke 59 |
| run 51 (`84e35fe6`) | **3597 / 0 / 18** | 520 passed | 2720 passed | 103 planned / 53 passed, 50 planned | 112 | browser **254 passed**, 2 skipped; smoke **59** |

Web 911 and 499; staging as code all checks ok. Strict mutation check: all **251** mutations of the changed files are noticed; the other 1208 of the 1459 are in files that did not change and did not run for this release. All 12 jobs and the images are green on `84e35fe6`; after it only documentation changed. In the full run one test of the Kubernetes driver failed on the busy build server; it passed with its whole file and five more times alone (T-617).

## Checks (2026-12-28 to 2027-01-03, `main` after the integration of run 50, on the build server)

`main` was `9063c640` (run 49): then `s3/small48-r2` with its own commits and one of the integration, `s3/web48` as one commit, `s3/a2w2-r2` with its own commits, `s3/gwfeed-r2` as one commit, one integration fix and the
documentation; linear. Conflicts: only the generated files (made again). **Migrations 0097 and 0098** (both 0097 on the branches); the files are `0001` to `0098`. No new secret. Details:
`docs/digests/2027-01-03-run50.md`; new backlog rows: `docs/backlog/2027-01-03-run50.md` (T-595 to T-612, P-285 to P-288, M-281 to M-287).

- **SMALL-48**: small faults of sign-in, comparisons, network drives and repeated requests are gone.
- **WEB-48**: the settings of an app show its log fields, and a manager confirms their classes; dialogs say how many invitations end.
- **A2W-2**: a renamed secret column stays secret, on every path of an agent.
- **GW-FEED**: the app gateways hear of a change within a second.
- **Integration**: both web pages shorten the long version of a template; a sign-out names its sign-ins to apps in one statement with a limit. Kimi's review of the integrated tip: CHANGES (2, both known limits of the rollout), then **APPROVE** twice, the last on `2879311a`.

Step 3 status after run 50 (`docs/STEP3.md` milestones): as after run 49.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 49 (`c759fb31`) | 3513 / 0 / 17 | 520 passed | 2720 passed | 103 planned / 53 passed, 50 planned | 112 | browser 254 passed, 2 skipped; smoke 59 |
| run 50 (`d2b424a3`) | **3572 / 0 / 18** | 520 passed | 2720 passed | 103 planned / 53 passed, 50 planned | 112 | browser **254 passed**, 2 skipped; smoke **59** |

Web 895 and 487; staging as code all checks ok; no file of `deploy/` changed. Strict mutation check: all **403** mutations of the changed files are noticed (36 of them are new or changed); the other 1035 of the 1438 are in files that did not change and did not run for this release. All 12 jobs and the images are green on `2879311a`; after it only numbers in the documentation changed. On `d2b424a3` one test of the supervisor that measures time failed on a slow runner (T-612); it passed on `2879311a` and six times in a row on the build server.

## Checks (2026-12-25 to 2027-01-02, `main` after the integration of run 49, on the build server)

`main` was `a48c7886` (run 48): then `s3/telekeep-r3` and `s3/t508` with their own commits, `s3/dbcopy`, `s3/dbclasses` and `s3/invrole` as one commit each, one integration fix and the documentation; linear. Conflicts:
the tests of migrations (DBCOPY next to A2W), the run of a migration (DB-CLASSES next to A2W and DBCOPY), the modules of the Postgres engine, the tests of identities, two backlog rows, and the generated files (made
again). **Migrations 0094 to 0096** (0089, 0080 and 0081 on the branches); the files are `0001` to `0096`. No new secret. Details: `docs/digests/2027-01-02-run49.md`; new backlog rows: `docs/backlog/2027-01-02-run49.md`
(T-578 to T-594, O-104, P-279, P-282 to P-284, M-278 to M-280) and `2027-01-01-t508.md`.

- **TELE-KEEP**: nothing older than the days of the plan is shown; network addresses in backend logs are replaced; a batch with many new errors is stored; one charge for each batch.
- **T-508**: an app whose role in a database ends loses its sessions.
- **DBCOPY**: making, branching and copying a database is a job that another server takes over; a running migration is not shown as failed.
- **DB-CLASSES**: a migration leaves no right to everybody; a decided secret is stored with its column; a copy that could not be dropped stays in the list of its source.
- **INV-ROLE**: a lowered role ends the open invitations that would give more.
- **Integration**: migration 0094 gives up after 10 seconds without its locks; the drop of a half-made database and the mark "in use" take one lock. Kimi's review of the integrated tip: APPROVE on the cards, CHANGES (7), then **APPROVE** twice, the last on `c759fb31`.

Step 3 status after run 49 (`docs/STEP3.md` milestones): as after run 48.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 48 (`2db2e289`) | 3398 / 0 / 16 (1198 + 1993 + 207) | 520 passed | 2720 passed | 103 planned / 53 passed, 50 planned | 112 | browser 254 passed, 2 skipped; smoke 59 |
| run 49 (`c759fb31`) | **3513 / 0 / 17** | 520 passed | 2720 passed | 103 planned / 53 passed, 50 planned | 112 | browser **254 passed**, 2 skipped; smoke **59** |

Web 881 and 473; staging as code 2606 `ok`. Strict mutation check: all 672 mutations of the changed files and of their shards are noticed; the other 733 of the 1405 are in files that did not change and ran in the scheduled nightly run on run 48. CI is
green on `c759fb31`.

## Checks (2026-12-24 to 2027-01-01, `main` after the integration of run 48, on the build server)

`main` was `694c31f5` (run 47 with OPS-12 and DIFF-1): then `s3/approver`, `s3/signin`, `s3/people`, `s3/imagelife-r2`, `s3/a2w-r4` and `s3/review46-r2`, one commit each, two integration fixes, a commit of tests and the documentation; linear. Conflicts:
the callback of the gateway (SIGN-IN next to GATEWAY-LOAD), the consent of an agent (PEOPLE next to IDEMP-1), the stores of tenants and identities (PEOPLE next to MAIL-1), the statement that stores a
decision on an approval (APPROVER next to IMAGE-LIFE), texts, and the generated files (made again). **Migrations 0089 to 0093** (0078, 0079, 0089, 0090 and 0089 on the branches); the files are `0001` to
`0093`. No new secret. Details: `docs/digests/2027-01-01-run48.md`; new backlog rows: `docs/backlog/2027-01-01-run48.md` (T-556 to T-577, B-78, P-275 to P-278, P-280, P-281, M-274 to M-277).

- **APPROVER**: the person who approves an agent's publish sees and binds the changed interfaces and secrets; hidden characters in names show as codes.
- **SIGN-IN**: 20 minutes for a sign-in; pages for a failed one, in English and Estonian; the core's own clients ignore a proxy of the environment.
- **PEOPLE**: grants and app roles for an address bind at the first sign-in; a removal ends what waits for the person's address.
- **IMAGE-LIFE**: the live version and the last 10 of an app stay; the deletion of older ones is built, counted and off.
- **A2W**: a destructive statement or a schema change of an agent waits for a person, who sees the tables; the approval holds for exactly that.
- **REVIEW-46**: a request that was repaired gets a new answer; a kept connection counts; one restore test at a time.
- **Integration**: the check of the images on the nodes knows a version that was given up (OPS-12 next to IMAGE-LIFE); the last checks of an approved statement read the rights as they are after the wait (A2W); the test of a removal expects no address in the journal (PEOPLE next to ERASE-1 of run 46), and a test of IMAGE-LIFE names the review rules of APPROVER. Kimi's review of the integrated tip: CHANGES (2), **APPROVE**, CHANGES (5), CHANGES (3), then **APPROVE** on `2db2e289`. TELE-KEEP was merged and taken out again after its own final check (T-567).

Step 3 status after run 48 (`docs/STEP3.md` milestones): as after run 47.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 47 (`2e7b6d51`) | 3278 / 0 / 14 (1179 + 1894 + 205) | 520 passed | 2720 passed | 103 planned / 51 passed, 52 planned | 112 | browser 253 passed, 3 skipped; smoke 59 |
| run 48 (`2db2e289`) | **3398 / 0 / 16** (1198 + 1993 + 207) | 520 passed | 2720 passed | 103 planned / 53 passed, 50 planned | 112 | browser **254 passed**, 2 skipped; smoke **59** |

Web 881 and 473; staging as code 2606 `ok`. Strict mutation check: all **1315** mutations are noticed. The 21 shards ran as named nightly runs on GitHub (five of them on `cb0da653` and one on `83a724d6`, both still with TELE-KEEP; the others on `2db2e289`); 18 were green, and in three of them one mutation each survived. The tests are repaired in `d2d14c45`, and the three are noticed now, on the build server. The 47 mutations of the two files that A2W and REVIEW-46 changed after the first runs, and the four new ones, ran again on the last tips. CI: green on `d2d14c45`, the last commit before the documentation (ci 51722764280, images 51722764397), and on `2db2e289`. The branch `integ48/imagelife` stays red: it has the old test of an approval without `review_rules`.

## Checks (2026-12-24 to 12-31, `main` after the integration of run 47, on the build server)

`main` was `f76593cf`: then `s3/publish2-r5`, `s3/mail1-r3`, `s3/gwload` and `s3/webtext`, one commit each (only the own commits of the last two), then the integration fixes and the
documentation; linear. Conflicts: the end of a server (IDEMP-1 next to PUBLISH-2), the send loop of the gateway (PUBLISH-2 next to GATEWAY-LOAD), stores and tests that two cards
extended, and the generated files (made again). **Migrations 0084 to 0088** (0076 and 0077 on the branches); the files are `0001` to `0088`. No new secret. Details:
`docs/digests/2026-12-31-run47.md`; new backlog rows: `docs/backlog/2026-12-31-run47.md` (T-539 to T-555, O-102, O-103, P-271 to P-274, M-271 to M-273) and `2026-12-24-gwload.md`.

- **PUBLISH-2**: a publish and a preview outlive their request and their server; the approver sees role powers, runtime, addresses, jobs and column classes; faults of the platform do not count for the
  automatic rollback.
- **MAIL-1**: a restore keeps the stricter class and its list of migrations; previews stop using an outdated masked branch; sessions of at most 90 days; invitations end with the rights of their sender;
  time limits for mail.
- **GATEWAY-LOAD**: limits for each source on values that Ruum does not know; one more try of a read when nothing of an answer came.
- **WEBTEXT**: the web app reads codes and details, never English sentences.
- **Integration fixes**: a confirmation of classes inside a migration does not wait for its own lock; a server that stops ends its keyed writes before its publishes; the key of a publish waits for its answer; an app
  gets a request twice at most; migration 0088 builds its index without a lock; the connection budget counts the migration locks (40 side connections for each server); texts of three audit actions; the test of a
  request with a body that finds no instance. Kimi's review of the integrated tip: CHANGES (6), then **APPROVE** on `2e7b6d51`.

Step 3 status after run 47 (`docs/STEP3.md` milestones): as after run 46.

One full check (`scripts/buildbox/check.sh` with `E2E=both`, key `integ47`) ran on `2e7b6d51`. After it come only one changed test (`fba73b6f`; the 28 migration tests of databases pass) and the documentation.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 46 (`6affbf72`; the browser suite again on `e49ee9c5`) | 3149 / 0 / 14 (1131 + 1813 + 205) | 520 passed | 2720 passed | 103 planned / 51 passed, 52 planned | 112 | browser 251 passed, 1 failed, 3 skipped, in both runs; smoke 59 |
| run 47 (`2e7b6d51`) | **3278 / 0 / 14** (1179 + 1894 + 205) | 520 passed | 2720 passed | 103 planned / 51 passed, 52 planned | 112 | browser **253 passed**, 3 skipped; smoke **59** |

The test kit ran with `RUUM_REQUIRE_IMPLEMENTED=1` on memory and on Postgres (0 operations without a case). The web tests pass on the Mac (836, and 439 with reworded server messages), with lint and
type check.

- **Strict mutation check**: all **1174** mutations are noticed, in three parts. The nightly run 51549196939 on `2e7b6d51`: 19 of 21 shards green. Shard `apps` stopped before its first mutation, because an older
  test of times failed on the busy runner (T-551); the whole shard passed on the build server (27 mutations). In shard `databases` one of 67 mutations survived,
  `databases-migration-decision-classes-on-failure`: the test is repaired in `fba73b6f`, and the mutation is noticed now (build server).
- **Mutation patterns**: **1174** (1075 of run 46); all match as they must (pre-push).
- **Migrations**: `0084` to `0088`; the files are `0001` to `0088`, dense, no duplicates.
- **`deploy/staging/tests/run.sh`** on the Mac: 2442 `ok`, no failure.
- **GitHub CI**: green on the tip `2e7b6d51` (ci 51541431724, images 51541431655), on `integ47/publish2` (ci 51534762165) and on `integ47/mail1` (ci 51535320077). The runs of `integ47/gwload` and
  `integ47/webtext` were cancelled, because the tip repairs a test that they lack.
- **gitleaks**: 0 leaks on `origin/main..` each pushed branch.

## Checks (2026-12-23 to 12-30, `main` after the integration of run 46, on the build server)

`main` was `bed1fb1a`: then `s3/appenv-r2`, `s3/sbx3-r1`, `s3/et-7`, `s3/idemp1-r2`, `s3/filessafe`, `s3/erase1`, `s3/lr2-r2` (with DB-RENEW) and `s3/datastg`, each
with the integration fixes that belong to it, then the documentation; linear. FILES-SAFE, ERASE-1 and DATA-STG are one commit each. Conflicts: the stores of agents, items and
contents (IDEMP-1, FILES-SAFE and TREE-1), the roles of apps in the data cluster (DB-RENEW and DATA-STG), the launch data of the supervisor, the names of the staging secrets and the
generated files (made again). **Migrations 0076 to 0083** (0072 to 0077 on the branches); the files are `0001` to `0083`. **Two new secret names**, `STG_PG_DATA_DBHOST_PASSWORD` and
`STG_PG_DATA_POOLER_PASSWORD`, which only the data cluster needs. Details: `docs/digests/2026-12-30-run46.md`; new backlog rows: `docs/backlog/2026-12-30-run46.md` (T-524 to T-538,
O-98 to O-101, P-266 to P-270, M-266 to M-270) and the files of the cards.

- **APP-ENV**: every sandbox gets `RUUM_ISSUER`, `RUUM_AUDIENCE` and `RUUM_ENV` at its next start.
- **SBX-3**: the supervisor starts an app only when the network rules hold for its pod (10 s at most).
- **IDEMP-1**: no query results and no codes in the idempotency table; a write ends without its client; reuse of any older refresh token ends the grant.
- **FILES-SAFE**: limits of time, memory and size of a comparison; a chunk in use is never collected; an expected version is compared where the new one is made; the final deletion of
  expired trash, off (`RUUM_TRASH_PURGE`).
- **ERASE-1**: the audit log goes after a year, its address and browser, the journal and the query log after 90 days; a dry run that counts (`server.retention`).
- **DB-RENEW, LR-2**: an app with a database is replaced before its password ends; open connections that move data keep an app awake.
- **DATA-STG**: a data cluster with a pooler for apps on staging, off (`DATA_CLUSTER=off`).
- **Integration fixes**: one form of the comment of an app role, read by the pooler too; a busy tree is a failure that is tried again in the clean-up of expired trash; a refusal that says
  when to try again gives its idempotency key up (T-421); the waits of a migration step fit its Job; a sweep counts a replaced app once (LR2-5); three tests. Kimi's review of the
  integrated tip: APPROVE in round 3 (`6a95b91e`).

Step 3 status after run 46 (`docs/STEP3.md` milestones): as after run 45. **M3**: an app with sign-in needs no setting of its own; the benchmark over MCP is open (M-2b, P-173). **M4**:
the report parts are 8 of 8 built; the widget stays off (P-204); scheduled jobs are on; R-6 and R-4 are not built.

One full check (`scripts/buildbox/check.sh` with `E2E=both`, key `integ46`) ran on `6affbf72`. After it come the shards of the mutation check, a comment, one stricter test and the
documentation.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 45 (`8a7c626f`; the browser suite on `6ded550a`) | 2992 / 0 / 12 (1080 + 1720 + 192) | 520 passed | 2720 passed | 103 planned / 51 passed, 52 planned | 112 | browser 252 passed, 3 skipped; smoke 59 |
| run 46 (`6affbf72`; the browser suite again on `e49ee9c5`) | **3149 / 0 / 14** (1131 + 1813 + 205) | 520 passed | 2720 passed | 103 planned / 51 passed, 52 planned | 112 | browser **251 passed, 1 failed**, 3 skipped, in both runs (see below); smoke **59** |

**The browser suite was not fully green on the build server.** In the first run `sharing.e2e.ts:227` waited too long for a click while the database stood still for up to 77 s (load 40); in the
second one Chromium crashed in `visual.e2e.ts:269` ("Target crashed"). Each test passed in the other run, and the whole suite passed in CI on `6a95b91e` and `e49ee9c5` (see also T-510).

The test kit ran with `RUUM_REQUIRE_IMPLEMENTED=1` on memory and on Postgres (0 operations without a case). The web tests pass on the Mac (787), with lint and type check.
`scripts/dbhost_check.sh` (315 checks) and `scripts/pooler_check.sh` pass.

- **Strict mutation check**: the sharded `nightly` (run 51484972857, strict, on `e90027ca`), 18 shards: **1074 of 1075 KILLED**, no BROKEN, SKIP or AMBIGUOUS, and **one SURVIVED**:
  `apps-sandbox-old-slot-instance-woken` of DB-RENEW. The rule held; a later check of the same card hid the change from the test. The test counts the wakes now (`e49ee9c5`), and the mutation is
  KILLED on the build server (strict).
- **Mutations run by hand** (strict): 11 of 11 KILLED: four of the changed rules in the data cluster and in the scope of agents, two of the idempotency keys, five of the age of an instance.
- **Mutation patterns**: **1075** (966 of run 45); all match as they must.
- **Migrations**: `0076` to `0083`; the files are `0001` to `0083`, dense, no duplicates.
- **`deploy/staging/tests/run.sh`** on the Mac: 2442 `ok`, no failure (`deploy/` did not change after it).
- **GitHub CI**: green on `integ46/appenv` (ci 51473083488, images 51473083408) and on the tip `e49ee9c5` (ci 51511248604, images 51511248544). `integ46/sbx3`, `et7`, `idemp1`, `filessafe`,
  `erase1` and `lr2` are red in the unit tests, all on the one test that the tip repairs (`an_app_with_the_sdk_needs_no_setting_in_a_pod`); `idemp1` and `erase1` also on
  `browserTelemetry.e2e.ts:301`, repaired on the tip too. They were not run again.
- **gitleaks**: 0 leaks on `origin/main..` each pushed branch.

## Checks (2026-12-23 to 12-29, `main` after the integration of run 45, on the build server)

`main` was the run 44 commit `9bfc32fc`: then `s3/jobs1-r1`, `s3/appkeys`, `s3/consent1` and `s3/tree1-r3`, each with the
integration fixes that belong to it, then the documentation; linear. Only the own commits of APP-KEYS (built on EGRESS-1)
and CONSENT-1 (built on GATEWAY-3) were taken. Conflicts: the deploy scripts and their tests (JOBS-1 next to EGRESS-1, OPS-9 and
OPS-10), the launch data of the supervisor, the hold of a report's raw copies (PRIV-2 next to CONSENT-1), two telemetry stores,
`main.rs` of the server, two design texts and the generated files (made again). **Migrations 0073** (CONSENT-1, 0051 on
its branch), **0074** and **0075** (TREE-1, 0072 and 0073 on its branch); the files are `0001` to `0075`. **One new secret name**,
`STG_RUNTIME_JOBS_TOKEN`, made by `secrets-init.sh`. Details: `docs/digests/2026-12-29-run45.md`; new backlog rows:
`docs/backlog/2026-12-29-run45.md` (T-511 to T-523, O-94 to O-97, P-261 to P-265, M-257 to M-265).

- **JOBS-1**: scheduled jobs go on on staging with one Secret and one setting (`jobs.enabled`); `isOwnJob` in the SDK; a live
  test with two runtime API processes; `ops/jobs-check.sh`.
- **APP-KEYS**: the gateway's public keys are a file in every sandbox, also over a rotation; the SDK refuses an unknown
  actor; a start waits for the first health result.
- **CONSENT-1**: no visit cookie; full recording only after a yes; the privacy paragraph; logs of apps go by the plan's days;
  shared values of a report go 30 days after it closes.
- **TREE-1**: a permission update that the engine refuses waits alone, and removals go on; one change of the tree of a space at a
  time; `ruum-server tree-repair` (a dry run first).
- **Integration fixes**: a report shows its encrypted copies no longer than the plan keeps the logs, also with a removed
  field; the receipt page's sentences about shared values; clean-ups try again when the tree is busy; the test of a slow purge tests its
  rule again; a stored permission row names each relationship once; `tree-repair` starts no workers; tests that two cards broke for each other. Kimi's review of
  the integrated tip: **APPROVE** for the first three cards (`9f92cd91`); with TREE-1 CHANGES (4 findings, all fixed), then **APPROVE** on `5ca69542`.
- 22 `et` messages are new and 2 changed (`machine`).

Step 3 status after run 45 (`docs/STEP3.md` milestones): M1 and M2 done. **M3**: an app in a sandbox can check its visitor; the
benchmark over MCP is open (M-2b, P-173). **M4**: the report parts are 8 of 8 built and use no cookie on the app's address; the
widget stays off (P-204) until the rest of T-235, T-492, P-202, P-203 and P-237 are done; R-5 goes on with the next release;
R-6 and R-4 are not built.

One full check (`scripts/buildbox/check.sh` with `E2E=both`, key `integ45`) ran on `8a7c626f`: all four cards, before the fix
after Kimi's re-check. Everything passed but **the browser tests**: one was a true fault between two cards (the test of full
recording, PRIV-2 next to CONSENT-1; fixed), four picture tests failed while two browser suites ran on the server at once (T-510).
On `5ca69542`, the last commit of product code, the build server ran clippy of `ruum-core` and `ruum-server` and the 397 tests of
the changed areas; CI ran everything. The commits after it change tests only. The browser suite ran again
on `6ded550a`; after it come only one repaired test and the list of the mutation shards: 251 passed at once, and one picture test (`desktop-dark › share`, a timeout under
load) passed in the script's own second try.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 44 (`ec5bb4d7`; second runs on `3eb7fc2c`) | 2872 / 0 / 10 (1051 + 1629 + 192) | 520 passed | 2720 passed | 103 planned / 51 passed, 52 planned | 112 | browser 246 passed, 3 skipped; smoke 59 |
| run 45 (`8a7c626f`; the browser suite on `6ded550a`) | **2992 / 0 / 12** (1080 + 1720 + 192) | 520 passed | 2720 passed | 103 planned / 51 passed, 52 planned | 112 | browser **252 passed** (1 of them in the second try), 3 skipped; smoke **59** |

The workspace count is the workspace without `ruum-dbengine` and `ruum-core`, then `ruum-core`, then
`ruum-dbengine`. The test kit ran with `RUUM_REQUIRE_IMPLEMENTED=1` on memory and on Postgres (0 operations without a case). There was
**one full check for the four cards**, not one per card: the server was short of memory and disk, and CI ran the whole suite on
each branch. The web tests pass on the Mac (786), with lint and type check; the tests of the Node SDK pass (98), and both copies
of the SDK in the gallery are equal to its build.

- **Strict mutation check**: the sharded `nightly` (run 51329062752, strict, on `6ded550a`) ran in 15 shards: **965 of 966 KILLED**,
  no BROKEN, SKIP or AMBIGUOUS, and **one SURVIVED**: `core-pool-guarded-work-cut` of CORE-3. The rule still held, but its test did not reach it
  any more after TREE-1. Repaired (`c46450e2`) and KILLED on the build server (strict). The shard `core` took 4 h 46 min of its
  5 hours, so the permission outbox has a shard of its own now (`authz`).
- **Mutations run by hand** (strict, on `5ca69542` or the commit before it): 17 of 17 KILLED (`panel/mut-integ45.log` and four more): the seven
  that the second review of TREE-1 asked for, two new ones of the integration, seven of the changed areas,
  and the survivor of the strict check after its repair.
- **Mutation patterns**: **966** (887 of run 44; the cards +77, the integration +2); all match once.
- **Migrations**: `0073` to `0075`; the files are `0001` to `0075`, dense, no duplicates.
- **`deploy/staging/tests/run.sh`** on the Mac: 2281 `ok`, no failure, on the tip of the first three cards (TREE-1 changes nothing in
  `deploy/`).
- **GitHub CI**: `integ45/jobs1` (ci 51281298511, images 51281298524) and `integ45/appkeys` (51288151908, 51288151296) green.
  `integ45/consent1` (51295519806): two jobs red, on three tests; one was the fault between PRIV-2 and CONSENT-1, two were
  races of older tests (an unfinished upload, the way back from a failed page). All three are fixed on the next branch, so
  that branch was not run again. `integ45/tree1`: its first run (51312563282) had one red test,
  that way back from a failed page; **on `6ded550a` everything is green** (ci 51327978367, images 51327978357).
  The last tip, with this page, is pushed as `integ45/final-r1`; the integrator's answer to the orchestrator names its CI result.
- **gitleaks**: 0 leaks on `origin/main..` each pushed branch.

## Checks (2026-12-23 to 12-28, `main` after the integration of run 44, on the build server)

`main` was the run 42 commit `2bae8db0`: then `s3/ops9-r2`, `s3/ops10-r2`, `s3/gateway3` and `s3/egress1`, each with
the integration fixes that belong to it (`ff60b5ec`, `2389bd42`, `8306d770`, `3eb7fc2c`), then a repaired mutation (`e2df72dd`) and the documentation; linear. GATEWAY-3 and EGRESS-1 were built on
older states of GW-2 and SANDBOX-2: only their own commits were taken. Conflicts: a comment in `proxy.rs`,
`deployments.rs`, the control port of the proxy, `wiring.rs`, the staging README, two lists of secret names, three
backlog files and the generated files (made again). **Migration 0072** (OPS-9; 0054 on its branch); the files are `0001` to
`0072`. **Three new secret names**, made by `secrets-init.sh`. One contract change is not an addition:
`loginStart` for an app answers `200` (P-258). Details: `docs/digests/2026-12-28-run44.md`; new backlog rows:
`docs/backlog/2026-12-28-run44.md` (T-499 to T-510, O-88 to O-93, B-77, P-256 to P-260, M-251 to M-256).

- **OPS-9**: the permission schema has a number, and an older server never writes over a newer one; the platform
  step restarts what reads a changed Secret or CA; the CA and the Zitadel token are renewed in time, with alarms; a
  restore test that compares; CI actions pinned by commit.
- **OPS-10**: NATS is out of staging and of the laptop stack; runs on the build server survive a dropped
  connection and leave nothing behind; `scripts/gen-all.sh`.
- **GATEWAY-3**: the code of an app sign-in is in no address; cookies as bytes; one strict check of paths; time
  limits of uploads; an app's report setting holds on the server; the report page shows the app's address.
- **EGRESS-1**: a credential per pod at the egress proxy, leases, a TLS control port, `egress.allow` on Kubernetes,
  the npm registry for builds, a live check. The internet of apps is on for staging (`egress.control`).
- **Integration fixes**: the permission schema has the number 2 (PRIV-1 changed it after OPS-9 was built); the byte
  counters of every proxy are read over the TLS control port (`EgressProxies`); a rollback to a server from before
  EGRESS-1 leaves the settings of that port out (an image label, `server.egressControlTls`); without the test app the
  internet check says SKIP and the release goes on; `ops/egress-off.sh`; `runtime.ephemeralStorage` is on (O-86); a
  launch claim counts as in work for 28 s, because a failed launch has two clean-ups now. Kimi's re-check of the
  integrated tip: round 1 CHANGES (one finding fixed, one withdrawn), round 2 **APPROVE** on `3eb7fc2c`.
- 2 `et` messages are new (`machine`).

Step 3 status after run 44 (`docs/STEP3.md` milestones): M1 and M2 done, and an app with npm packages can be built on
staging. **M3**: the benchmark over MCP is open (M-2b, P-173). **M4**: the report parts are 8 of 8 built and the
gateway's findings are closed; the widget stays off (P-204) until the rest of T-235, T-492, P-202, P-203 and P-237 are
done; R-5 is built (off), R-6 and R-4 are not.

One full check (`scripts/buildbox/check.sh` with `E2E=both`, key `integ44`) ran on `ec5bb4d7`: all four cards, before
the fix after Kimi's re-check. **Three tests failed in it, under load, and all three passed in a second run** on
`3eb7fc2c`: one check of the permission matrix on Postgres (its seed waited over 20 s for a lock, T-509), and two browser
tests (T-510). They also passed in CI, on every branch. On `3eb7fc2c`, the last commit of product code, the build server also ran fmt, clippy and
all tests of `ruum-runtime` (229 passed).

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 42 (`ca942a64`) | 2803 / 1 / 10 (993 + 1618 + 192) | 520 passed | 2720 passed | 103 planned / 51 passed, 52 planned | 112 | browser 241 passed, 3 skipped; smoke 59 |
| run 44 (`ec5bb4d7`; second runs on `3eb7fc2c`) | **2872 / 0 / 10** (1051 + 1629 + 192) | 520 passed | 2720 passed (first run: 2719) | 103 planned / 51 passed, 52 planned | 112 | browser **246 passed**, 3 skipped (first run: 244); smoke **59** |

The workspace count is the workspace without `ruum-dbengine` and `ruum-core`, then `ruum-core`, then
`ruum-dbengine`. The test kit ran with `RUUM_REQUIRE_IMPLEMENTED=1` on memory (101 tests) and on Postgres (101 tests, 0 operations
without a case). The web tests pass on the Mac (781), with lint and type check.

- **Strict mutation check**: the sharded `nightly` (run 51234311256, strict, on `3eb7fc2c`): **886 of 887 KILLED** in 15 shards, no SURVIVED, SKIP or
  AMBIGUOUS, and **one BROKEN**: `egress-resolve-again` no longer compiled, because EGRESS-1 changed the function that it calls.
  Repaired (`e2df72dd`) and KILLED on the build server (strict). No rule was open. The longest shard (`rest`) took 3 h 27 min; its limit is 5.
- **Mutation patterns**: **887** (841 of run 42; the cards +44, the integration +2); all match once.
- **Migrations**: `0072`; the files are `0001` to `0072`, dense, no duplicates.
- **`deploy/staging/tests/run.sh`** on the Mac: 2128 `ok`, no failure (T-349 is fixed). The test of the internet check needs
  Linux: it ran on the build server, with the tests of `scripts/buildbox/`, and in CI. All passed. shellcheck is clean.
- **GitHub CI**: green at the first attempt on every pushed branch: `integ44/ops9` (ci 51214203388, images 51214203337),
  `integ44/ops10` (51217723547, 51217723484), `integ44/gateway3` (51220847439, 51220847327) and `integ44/egress1` (51227140051, 51227140237).
  The last tip, with this page, is pushed as `integ44/final`; the integrator's answer to the orchestrator names its CI result.
- **gitleaks**: 0 leaks on `origin/main..` each pushed branch.

## Checks (2026-12-22 to 12-27, `main` after the integration of run 42, on the build server)

`main` was the run 41 commit `25826f7a` and one docs commit (`3978c37f`, design 11.2.1 and 11.2.2): then `s3/core-3`
(`889e47e5`), `s3/sqlsafe` (`7bac196b`), `s3/sbx-2` (`ff3b8042`), `s3/gw-2-r1` (`cde51956`), `s3/priv-1-r2` (`da963ee3`),
`s3/priv-2-r2` (`2707f8f9`) and `s3/sandbox2-r2` with the integration fixes (`a5173638`), then the mutation shards
(`3459d909`), the two mutations that survived (`2c9d0127`) and the documentation; linear. **The checks below ran on the same commits before that docs commit came in**
(`fdcaa174`, `b3d11538`, `bf04753c`, `cbfdabb1`, `fcedd497`, `4c31de0f`, `b55e232e`, `f977de6b`, `aff802f3`): the trees differ only
in `docs/DESIGN.md`. Conflicts: STEP3,
`postgres_mask.rs`, three files of the sandbox driver, two backlog files and the generated files (made again).
**Migrations 0054 to 0069** (CORE-3; 0047 to 0062 on its branch; 0055 to 0069 build an index `CONCURRENTLY`), **0070**
(SQL-SAFE) and **0071** (SANDBOX-2); the files are `0001` to `0071`. No new secret and no setting to enter. One
contract change is not purely an addition: `email` can be absent in answers (P-254). Details:
`docs/digests/2026-12-27-run42.md`; new backlog rows: `docs/backlog/2026-12-27-run42.md` (T-476 to T-498, O-85 to
O-87, B-76, P-251 to P-255, M-247 to M-250).

- **CORE-3**: limits of the core pool (120, 100 and 60 s), a list of functions and no index order for public
  queries, an index for each foreign key that a purge checks, the plan gate's trigger dropped.
- **SQL-SAFE**: bounds of the parser, of cells and of answers (a patched `sqlx-postgres` in `third_party/`), the strictest
  class of children and partitions, `EXPLAIN` only with `manage`.
- **SBX-2**: a file size limit in sandboxes and builds, the policy agent fails closed, addresses at most 1 s old, a
  build waits for its network policies, section 6 of the live probe.
- **GW-2**: `401` for platform secrets, shares of open requests, bounded buffers, limits of report and telemetry bodies.
- **PRIV-1**: a `signed_in` publication gives `use` and not `view` (step 1 of 3, T-488); revealed values need `edit` on
  the app; published views show no pseudonyms.
- **PRIV-2**: more forms in the scrubber, personal browser routes, a true report page.
- **SANDBOX-2**: the pod as sent is in the seal, a crashed sandbox starts again, launch places per tenant.
- **Integration fixes**: two tests that did not compile next to another card; a wake moves `PATH` and `LD_*` of an older
  record before it makes the pod (Kimi's re-check, round 1 CHANGES with 2 findings, one fixed and one withdrawn; round 2
  **APPROVE** on `b55e232e`, and again on the last commits); the mutation check has 15 shards (T-475); two
  mutations that survived the strict check are killed again.
- 14 `et` messages are new or changed (`machine`).

Step 3 status after run 42 (`docs/STEP3.md` milestones): M1 and M2 done. **M3**: the benchmark over MCP is open (M-2b,
P-173). **M4**: the report parts are 8 of 8 built and T-451 and T-452 are fixed; the widget stays off (P-204) until the
rest of T-235, T-492, P-202, P-203 and P-237 are done; R-5 is built (off), R-6 and R-4 are not. The fixes of T-5's two
reviews are on `main`, but for T-444, T-453, T-484 and T-498.

One full check (`scripts/buildbox/check.sh` with `E2E=both`, key `integ42`) ran on `ca942a64`: all seven cards,
before the last two fixes. It ended with **one failure**: a test of SBX-2, the fault between two cards that the
next commit fixes (`b55e232e`). Everything else passed in that one call, the browser suite and
`the_builder_holds` included. On `aff802f3` the build server ran again: fmt, clippy,
all tests of `ruum-gateway`, `ruum-runtime`, `ruum-runtime-api` and `ruum-server`, the smoke script (59), and 15 times the
test that failed once in CI: all passed. On the last code commit (`2c9d0127`, a test and three mutations) it ran
clippy and tests of `ruum-gateway`: passed.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 41 (`aa28cc44`) | 2651 / 1 / 9 (936 + 1535 + 180) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser 241 passed, 3 skipped; smoke 59 |
| run 42 (`ca942a64`; the failure is fixed in `b55e232e`) | **2803 / 1 / 10** (993 + 1618 + 192) | 520 passed | 2720 passed | 103 planned / 51 passed, 52 planned | 112 | browser **241 passed**, 3 skipped; smoke **59** |

The workspace count is the workspace without `ruum-dbengine` and `ruum-core`, then `ruum-core`, then
`ruum-dbengine`. The test kit passes on memory (101 tests) and on Postgres (101 tests, 0 operations without a
case), both with `RUUM_REQUIRE_IMPLEMENTED=1`. The web tests pass on the Mac (780), with lint and type check.

- **Strict mutation check**: the sharded `nightly` (run 51145707659, strict, on `c4a19f7b`): **838 of 840 KILLED** in 15 shards, no SKIP,
  BROKEN or AMBIGUOUS, and **two SURVIVED**. `gateway-socket-buffers-unbounded`: its test depended on the kernel of the
  machine; a new test asks the socket. `privacy-unconfirmed-as-normal`: SQL-SAFE holds the rule at two places now, so
  breaking one was not enough; the mutation breaks both, and a new one breaks the first alone. **No rule was broken**:
  both holes were in the tests. The three mutations are KILLED on the build server (strict) with the commit
  `2c9d0127`. So are the 8 mutations of the test that waits now. The longest shard took 3 hours (before the
  split, `rest` hit its limit of 5); the split works, and the whole new set of 841 has not run in one go yet.
- **Mutation patterns**: **841** (714 of run 41; the cards +126, the integration +1); all match once.
- **Migrations**: `0054` to `0071`; the files are `0001` to `0071`, dense, no duplicates.
  `nodes::purge_index_tests` passes with the tables of runs 40 and 41.
- **`deploy/staging/tests/run.sh`** on the Mac: 1944 `ok` and the one known failure, "sshd -T effective settings" (T-349, the
  test and not the config). CI "staging as code" passed on every branch.
- **GitHub CI**: green on every pushed branch: `integ42/core-3` (ci 51137156215, images 51137156401),
  `integ42/sqlsafe` (51137239537, 51137239555), `integ42/sbx-2` (51137248519, 51137248687), `integ42/gw-2` (51137261127,
  51137261119), `integ42/priv-1` (51137270063, attempt 2 after a DNS fault of the runner; 51137270100),
  `integ42/priv-2` (51137281253, 51137281660) and `integ42/sandbox-2` at `f977de6b` (51163500192, 51163500208). The run
  before on `integ42/sandbox-2` (`b55e232e`) failed once in a test of GW-2 that did not wait for a connection to be freed; the test waits now.
  The last tip, with this page, is pushed as `integ42/final`; the integrator's answer to the orchestrator names its CI result.
- **gitleaks**: 0 leaks on `origin/main..` each pushed branch.

## Checks (2026-12-22 to 12-26, `main` after the integration of run 41, on the build server)

`main` was the run 40 docs commit `138f6150`: then `s3/docs-41` (no rebase needed, `995cb1a8`), then
`s3/i-8` (rebased, one conflict in `ruum-server` `main.rs`, its migration renumbered, `f160dc55`), then
`s3/r-5` (rebased with conflicts in five files, both sides kept, its migrations renumbered,
`11604ec4`), then the integration fix (`aa28cc44`), then the documentation; linear. **Migrations
0051** (I-8), **0052** and **0053** (R-5; 0053 builds an index `CONCURRENTLY`), expand only; the files are
`0001` to `0053`. No contract change, no new secret, no setting to enter, no new or changed `et`
message. Details: `docs/digests/2026-12-26-run41.md`; new backlog rows:
`docs/backlog/2026-12-26-run41.md` (T-363 to T-475, P-241 to P-250, O-71 to O-84, M-244 to M-246).

- **docs41**: decisions 0011 (keeping times, the last 10 versions, no rollback from one visitor's
  crash, events in Postgres without NATS) and 0012 (sign-in for outside services); nothing of them is
  built. 286 old backlog rows closed.
- **I-8**: the use of apps is stored per app, meter, payer and hour; `Usage.apps` is filled; the hard
  caps are built and off for every plan (P-249, T-462). The request counts need the gateway's
  credential.
- **R-5**: jobs of `app.yaml` run once per due time over all replicas; off until
  `RUUM_RUNTIME_JOBS_TOKEN_FILE` is deployed on both sides (O-83, after T-470).
- **Integration fix**: Kimi's re-check of the integrated tip, round 1 CHANGES (a job could wake a space
  over its usage cap; the rebuild of a release made by a rollback was not metered; both fixed), round 2
  **APPROVE** on `aa28cc44`.

Step 3 status after run 41 (`docs/STEP3.md` milestones): M1 and M2 done. **M3**: the benchmark over MCP
is open (M-2b, P-173). **M4**: the report parts are 8 of 8 built, the widget stays off (P-204) until the
rest of T-235, the fixes of T-451 and T-452 (run 42), P-202, P-203 and P-237 are done (the edge check
T-348 passed at run 40's release); of the other cards of M4, R-5 is built (off), R-6 and R-4 are not. The reviews of T-5 are done,
their fixes are in run 42.

One full check (`scripts/buildbox/check.sh` with `E2E=both`, key `integ41`) ran on `aa28cc44`, the final
code. It did **not** pass in one call: two steps failed, both on the busy build server.

- **`the_builder_holds`** failed, and failed again when repeated: "listing build images: Timeout error".
  The Docker engine there needs over 2 minutes to list images by label (743 images; O-84). **It did not
  pass on the build server in this run.** It passed in CI on the same commit.
- **The browser suite** first ended with 232 passed and 9 failed: seven pages did not show what the test
  waited for, one snapshot differed by 2 %, one browser closed. The load was up to 50. The traces were lost
  (the integrator's next run deleted them), so the cause is **not proven**. The repeated suite passed whole
  (241), and so did CI on the same commit. This run changed no file of `web/`.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 40 (`f1e98f91`) | 2556 / 0 / 9 (913 + 1463 + 180) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser 241 passed, 3 skipped; smoke 59 |
| run 41 (`aa28cc44`; see above) | **2651 / 1 / 9** (936 + 1535 + 180) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser **241 passed**, 3 skipped (second run and CI); smoke **59** |

The workspace count is the workspace without `ruum-dbengine` and `ruum-core`, then `ruum-core`, then
`ruum-dbengine`; the one failure is `the_builder_holds`. The test kit passes on memory (101 tests) and on
Postgres (101 tests, 0 operations without a case), both with `RUUM_REQUIRE_IMPLEMENTED=1`. fmt and clippy
(`-D warnings`) are clean.

- **Strict mutation check**: the sharded `nightly` on `integ41/r-5` at `aa28cc44` (run 51062665767, strict):
  dbengine 207, runtime 85, telemetry 56, apps 54, databases 47, core 43, issues 34, apps-binding 33,
  databases-query 27, apps-roles 25: 611 of 611 KILLED. The shard `rest` was cut off by its 5-hour limit after 102 of its 103, all KILLED
  (T-475); the last one, `webdav-content-safety`, was KILLED in a run of its own (51133187066, strict). So
  **714 of 714 KILLED** in two runs, no SKIP, BROKEN, AMBIGUOUS or SURVIVED. The first run ends as `cancelled`.
- **Mutation patterns**: **714** (669 of run 40; the two cards +42, the integration +3); all match once.
- **Migrations**: `0051` to `0053`; the files are `0001` to `0053`, dense, no duplicates.
- **`deploy/staging/tests/run.sh`** on the Mac (on R-5's tip before the integration fix, which changes nothing
  under `deploy/`): 1918 `ok` and the one known failure, "sshd -T effective settings" (T-349, the test and
  not the config). CI "staging as code" passed on every branch.
- **GitHub CI**: `integ41/docs-41` ci 51051363705 and images 51051363903, `integ41/i-8` ci 51051371478 and
  images 51051371384, `integ41/r-5` at `aa28cc44` ci 51056368275 and images 51056368293: green, no rerun. The
  first push of `integ41/r-5` (`11604ec4`) did not compile its job tests; its runs were cancelled.
- **gitleaks**: 0 leaks on `origin/main..integ41/docs-41`, `..i-8` and `..r-5`.

## Checks (2026-12-21 to 12-25, `main` after the integration of run 40, on the build server)

`main` was the run 39 docs commit `3ab39b5a`: then `s3/rt-sec` (no rebase needed, `b06843df`), then
`s3/report-6` (rebased without a conflict, `6466e2cf`), then `s3/app-heal` (rebased with
conflicts in the app stores, `apps/mod.rs`, `tests/run.sh` and STEP3, both sides kept, its
migrations renumbered, `4d4b0f13`), then the integration fix `integ40/heal-drop-lock`
(`f1e98f91`), then the documentation; linear. **Migrations 0047** (RT-SEC) and **0048 to 0050**
(APP-HEAL; 0049 and 0050 build an index `CONCURRENTLY`), expand only; the files are `0001` to
`0050`. Additive contract changes: the reason `image_rebuilding`, the header
`Ruum-Report-Address`. No new secret and no setting to enter; a release needs
`STG_SMOKE_REPORT_HOST` now. Details: `docs/digests/2026-12-25-run40.md`; new backlog rows:
`docs/backlog/2026-12-25-run40.md` (T-349 to T-362, P-238 to P-240, M-241 to M-243).

- **RT-SEC**: `peer/tenant` on its own listener 8496 (T-275); run tokens of a start before a
  release and of a preview rest on stored records with bounds (T-307, T-308); a new key is
  accepted by every checker before it signs (T-276, a live rotation is owed).
- **REPORT-6**: the release proves the client address of a report through the edge (T-348, first
  pass at the release); the filing measured on staging, at least 15 reports a second (T-343).
- **APP-HEAL**: a lost image of a release is rebuilt from its stored source (T-288, live check
  owed); content maintenance holds a deployment's source versions (T-286).
- **Integration fix**: the staging check that deletes a live image holds the live switch. Kimi's
  final re-check of the integrated tip: round 1 CHANGES (6: 1 fixed, 5 answered), round 2
  CHANGES (a stale comment, fixed; a race older than the run, T-361), round 3 **APPROVE** on
  `f1e98f91`.
- No new or changed `et` message.

Step 3 status after run 40 (`docs/STEP3.md` milestones): M1 and M2 done. **M3**: the benchmark
over MCP is open (M-2b, P-173). **M4**: **8 of 8 parts built**; T-326 passed at run 39's release
and T-343 is measured; the report widget stays off (P-204, the person's decision) until the first
passing edge check (T-348), the error-group link (rest of T-235) and P-202, P-203, P-237.

The build server was shared with five other builds and ran out of memory and disk, so the full
check (`scripts/buildbox/check.sh` with `E2E=both`, key `integ40`) on `4d4b0f13` (the three cards)
did **not** pass in one call: the compiler of `ruum-core` was killed, `the_builder_holds` hit a
timeout of the Docker engine, and four test kit binaries were missing on Postgres (the integrator
had deleted them to free disk; its mistake). Each of them passed in later runs on the final code
`f1e98f91`, together with fmt, clippy of the workspace, all of `ruum-core`, `ruum-runtime`,
`ruum-runtime-api` and `ruum-server`, `--check-patterns` and the smoke script. The browser suite
passed whole on the cards' tip (241) and in CI on `f1e98f91`, but **not on the build server on
`f1e98f91`**: two runs ended with 240 of 241, each with another failed test (axe on phone dark; an
upload right after opening a folder). The traces show the cause in both: Chromium dropped a script
of the first page with `net::ERR_NETWORK_CHANGED`, which it does when a network interface of the
host changes (other agents started containers; T-362). Logs:
`ruum-server-wt/integ40-tmp/check1.log`, `final.log`, `final2.log`, `final3.log`.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 39 (`b40823d1`) | 2515 / 0 / 9 (901 + 1434 + 180) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser 241 passed, 3 skipped; smoke 59 |
| run 40 (`f1e98f91`; see above) | **2556 / 0 / 9** (913 + 1463 + 180) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser **241 passed**, 3 skipped (cards' tip and CI); smoke **59** |

The workspace count is the workspace without `ruum-dbengine` and `ruum-core` (on the cards' tip),
`ruum-core` (on the final code) and `ruum-dbengine`. The test kit passes on memory (101 tests) and
on Postgres (101 tests, 0 operations without a case), both with `RUUM_REQUIRE_IMPLEMENTED=1`. fmt
and clippy (`-D warnings`) are clean.

- **Strict mutation check**: the sharded `nightly` on `integ40/heal-drop-lock` at `1f37394a` (run
  50996675059, strict; the final commit `f1e98f91` changes only a doc comment): dbengine 204,
  runtime 85, rest 61, telemetry 56, apps 54, databases 47, core 43, issues 34, apps-binding 33,
  databases-query 27, apps-roles 25: **669 of 669 KILLED**, no SKIP, BROKEN, AMBIGUOUS or
  SURVIVED. Longest shard: rest, about 2 h 52 min.
- **Mutation patterns**: **669** (646 of run 39; RT-SEC +5, REPORT-6 +1, APP-HEAL +16, the
  integration +1); all match once.
- **Migrations**: `0047` to `0050`; the files are `0001` to `0050`, dense, no duplicates.
- **`deploy/staging/tests/run.sh`** on the Mac, twice (cards' tip and final code): 1918 `ok` and
  **one failure both times, "sshd -T effective settings"**. The test is wrong there, not the
  config: OpenSSH 10.6 of this macOS prints the keywords in mixed case (T-349; read by hand:
  forwarding is off for every other user, `local` for `ruumtunnel`). The test was not changed. CI
  "staging as code" passed on every branch.
- **GitHub CI**: `integ40/rt-sec` ci 50991500450 and images 50991500173, `integ40/report-6` ci
  50991500834 and images 50991500806, `integ40/app-heal` ci 50991502510 and images 50991502464:
  green at the first attempt. `integ40/heal-drop-lock` ci 51000424379 and images 51000424440:
  green; one job was run again (`the_sandbox_holds`: the runner's DNS failed in the control
  network too, T-351; log `panel/ci-integ40-157452113963.log`).
- **gitleaks**: 0 leaks on `origin/main..integ40/rt-sec`, `..report-6`, `..app-heal` and
  `..heal-drop-lock` (8, 12, 22, 24 commits).

## Checks (2026-12-20 to 12-24, `main` after the integration of run 39, on the build server)

`main` was the run 38b docs commit `4a139824`: then `s3/limits-3` (no rebase needed,
`adab2d37`), then `s3/report-5` (one chart conflict, both env entries kept, `81caea6a`), then
`s3/report-lim` (one conflict in the gateway's `token.rs`, both derived keys kept, `b40823d1`),
then the integration fix `integ39/visit-pool` (`241c88c1`), then the documentation; linear.
**Migration 0046** (`0046_gateway_visit_map.sql`, REPORT-5), expand only; the files are `0001` to
`0046`. Additive contract text only (`copyNode`, `contracts/providers/README.md`). **One new
staging secret** `STG_GATEWAY_TELEMETRY_TOKEN` (`secrets-init.sh`, the platform step) and one new
`secrets.env` line `STG_SMOKE_REPORT_HOST`; no new server setting (the chart sets
`RUUM_PLAN_DOWNGRADES=on`). Details: `docs/digests/2026-12-24-run39.md`; new backlog rows:
`docs/backlog/2026-12-24-run39.md` (T-335 to T-348, P-235 to P-237, M-237 to M-240).

- **LIMITS-3**: copies of apps and databases count against the plan under the limit lock, the
  hold confirmed before the commit (T-319); a held app call counts once against the caller's rate
  through a single-use chained mark that every core replica checks (T-312); `on` in the chart
  (T-331).
- **REPORT-5**: the gateway's report credential on staging (O-65); the visit map shared by the
  replicas, only for apps with reports on (T-325); the replica check in `status.sh --checks` and
  `release.sh` (T-326, live at the release); the connection budget (T-327; finding T-339).
- **REPORT-LIM**: measured limits (T-232, P-237), anonymous visitors counted by client address
  (T-233), the full shared store per tenant (T-234), admission turns per tenant and replica.
- **Integration fix**: the visit store has its own pool of one connection (Kimi's final re-check
  round 1: CHANGES, 1 high, 1 medium; round 2 **APPROVE** on `241c88c1`); a gateway pod opens at
  most 13 connections.
- No new or changed `et` message.

Step 3 status after run 39 (`docs/STEP3.md` milestones): M1 and M2 done. **M3**: the benchmark
over MCP is open (M-2b, P-173). **M4**: **8 of 8 parts built**; T-325, T-232 to T-234 and O-65 are
done, T-326 closes with the first passing release run; the report widget stays off (P-204, the
person's decision) until that run, the filing measurement (T-343), the error-group link (rest of
T-235) and P-202, P-203, P-237. C-4: plan limits hold for typed copies too.

Full build-server check (`scripts/buildbox/check.sh` with `E2E=both`, key `integ39`) on
`b40823d1` (the three cards): **every step passed in one call** (`=== ALL 0`, 2 h 25 min;
`integ39-tmp/check1.log`). On the integration fix `241c88c1` (only `ruum-gateway`, the staging
README, a chart comment and `connection-budget.sh`): every `ruum-gateway` test binary, then on
the final code fmt, clippy of the workspace, `--check-patterns` and both e2e scripts (`=== ALL
0`; `integ39-tmp/final.log`).

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 38b (`d3cb562b`) | 2469 / 0 / 9 (867 + 1422 + 180) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser 241 passed, 3 skipped; smoke 59 |
| run 39 (`b40823d1`) | **2515 / 0 / 9** (901 + 1434 + 180; the fix adds 1 gateway test: 2516) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser **241 passed**, 3 skipped; smoke **59** (also on `241c88c1`) |

The test kit passes on memory (101 tests) and on Postgres (101 tests, 0 operations without a
case), both with `RUUM_REQUIRE_IMPLEMENTED=1`. fmt and clippy (`-D warnings`) are clean.

- **Strict mutation check**: the sharded `nightly` on `integ39/visit-pool` at `241c88c1` (run
  50704083284, strict, the final code): dbengine 203, runtime 80, rest 58, telemetry 56,
  databases 47, core 43, apps 40, issues 34, apps-binding 33, databases-query 27, apps-roles 25:
  **646 of 646 KILLED**, no SKIP, BROKEN, AMBIGUOUS or SURVIVED. Longest shard: runtime about
  2 h 37 min. (The first dispatch on `integ39/report-lim`, run 50699969906, stayed queued and was
  cancelled.)
- **Mutation patterns**: **646** (617 + LIMITS-3 12, REPORT-5 7, REPORT-LIM 10); all match once.
- **Migrations**: `0046`; the files are `0001` to `0046`, dense, no duplicates.
- **GitHub CI**: `integ39/limits-3` ci 50694666381, `integ39/report-5` ci 50694670346,
  `integ39/report-lim` ci 50694673575, `integ39/visit-pool` ci 50703980617, and their images
  runs: green at the first attempt (the tenant isolation job and the three permission shards
  included).
- **`deploy/staging/tests/run.sh`** on the Mac: all passed on `241c88c1` (1786 `ok`); the first
  run on `b40823d1` had one timing failure under a load average of 15 to 18 (upgrade-talos,
  untouched by the run).
- **gitleaks**: 0 leaks on `origin/main..integ39/limits-3`, `..report-5`, `..report-lim` and
  `..visit-pool` (7, 10, 16, 17 commits).

## Checks (2026-12-20, `main` after the fix round of run 38b, on the build server)

`main` was the run 38 integration `09207e32`: then `s3/plan-2c` (3 commits, no rebase needed;
pushed as `integ38b/plan-2c`, `d3cb562b`), then the documentation; linear. **No new migration
file**: PLAN-2c edited the unreleased `0044_tenant_version_grace.sql` in place (the trigger
`tenants_plan_gate`); the files are still `0001` to `0045`. Additive contract changes (admin):
the hint `plan_downgrades_paused`, the limit name `guest_agents`. **One new optional setting**,
`RUUM_PLAN_DOWNGRADES` (unset: `paused`); no new secret. Details: `docs/digests/2026-12-23-run38.md`
(section "Fix round run 38b"); new backlog rows: `docs/backlog/2026-12-23-run38.md` (section "Fix
round run 38b": T-331 to T-334, P-234, M-235, M-236).

- **Kimi's final re-checks on the run 38 `main`**: GW-SHARED **APPROVE**; PLAN-2 CHANGES (2
  medium), fixed by **PLAN-2c** with a Kimi **APPROVE** on `23d0ad65`. **T-324 is closed.**
- **PLAN-2c**: a smaller plan checks each guest's live agents against the guest limit, under the
  limit hold (both stores); every plan change with a lower limit waits for
  `RUUM_PLAN_DOWNGRADES=on` (`409 plan_downgrades_paused`), and migration 0044's trigger lets no
  server of the previous release change a plan (a deliberate exception to the schema rule,
  design 12.7, P-234). **Release rule**: leave the setting unset for the rollout, set `on` when
  only new pods run, `paused` before a rollback; no rollback while a version grace is active.
- No new or changed `et` message.

Step 3 status after run 38b (`docs/STEP3.md` milestones): unchanged from run 38. M1 and M2 done.
**M3**: the benchmark over MCP is open (M-2b, P-173). **M4**: **8 of 8 parts built**; the report
widget stays off (P-204) until T-325, T-326, the rest of T-235, T-232 to T-234 and P-202, P-203.
C-4: plan limits hold under races and during a rollout, except typed copies (T-319).

Full build-server check (`scripts/buildbox/check.sh` with `E2E=both`, key `integ38b`) on
`d3cb562b` (`main`'s code): **every step passed in one call** (`=== ALL 0`, 2 h 26 min;
`integ38b-tmp/check1.log`).

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 38 (`4fd991f2`) | 2460 / 0 / 9 (867 + 1413 + 180) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser 241 passed, 3 skipped; smoke 59 |
| run 38b (`d3cb562b`) | **2469 / 0 / 9** (867 + 1422 + 180) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser **241 passed**, 3 skipped; smoke **59** |

The test kit passes on memory (101 tests) and on Postgres (101 tests, 0 operations without a
case), both with `RUUM_REQUIRE_IMPLEMENTED=1`. fmt and clippy (`-D warnings`) are clean.

- **Strict mutation check**: the sharded `nightly` on `integ38b/plan-2c` at `d3cb562b` (run
  50562928613, strict): **617 of 617 KILLED**, no SKIP, BROKEN, AMBIGUOUS or SURVIVED.
- **GitHub CI**: `integ38b/plan-2c` ci 50562865035 and images 50562865061: green at the first
  attempt (the tenant isolation job and the three permission shards included).
- **`deploy/staging/tests/run.sh`** on the Mac: 1440 `ok`; its 4 chart tests could not start the
  helm container (Docker on the Mac: `read-only file system`, M-236); CI "staging as code" passed
  them.
- **gitleaks**: 0 leaks on `origin/main..integ38b/plan-2c` (25 commits).

## Checks (2026-12-19 to 12-23, `main` after the integration of run 38, on the build server)

`main` was `0e5bc04c`: then `s3/plan-2` (no rebase needed, `10ce64c4`), then `s3/report-4`
(clean rebase, `2443fe52`), then `s3/gw-shared` (clean rebase; its migration renumbered to 0045,
`4fd991f2`; the gateway role's connection limit raised to 40, `a94bd5e5`), then the
documentation; linear. **Migrations 0044** (`0044_tenant_version_grace.sql`, PLAN-2) and
**0045** (`0045_gateway_report_state.sql`, GW-SHARED), both expand only; the files are `0001` to
`0045`. Additive contract changes: `409` on `registerAgent`, `enableAgent`, `oauthConsent`,
`putContent`; `details.versions_kept_days` in the admin contract; later `links` keys in
`issue.schema.json`; one sentence on `handOffAppReport`. No new setting, no new secret. Details:
`docs/digests/2026-12-23-run38.md`; new backlog rows: `docs/backlog/2026-12-23-run38.md` (T-319
to T-330, P-231 to P-233, M-233, M-234).

- **PLAN-2**: the tenant row is the limit lock; counted writes read the plan under it, the plan
  change counts and writes under it (T-314, except typed copies, T-319); re-enabling an agent
  counts (T-315); a lowered version limit keeps the history 30 days (T-316); the dialog says when
  each lower limit acts (T-317); four mutations (T-318). **Release rule**: no plan change that
  lowers a version limit during the rollout, no rollback while a version grace is active.
- **REPORT-4**: atomic report filing (T-231), later `links` keys kept (T-239), the real-gateway
  browser run (T-241), the live report header check in `status.sh --checks` (T-242).
- **GW-SHARED**: report codes, sessions and limit windows in the platform's Postgres through nine
  functions of the gateway role, shared by every replica (T-235, without the visit map, T-325);
  `Sec-Fetch-Dest: document` on the handoff.
- **Kimi**: REPORT-4 APPROVE on `21b33df8`; PLAN-2 and GW-SHARED approved on earlier heads, their
  last re-checks owe a verdict (Kimi monthly limit; T-324: run them on `main` before the
  release).
- 4 new or changed `et` messages in state `machine` (listed in the digest for Astra).

Step 3 status after run 38 (`docs/STEP3.md` milestones): M1 and M2 done. **M3**: unchanged (the
M3 benchmark over MCP is open, M-2b, P-173). **M4**: **8 of 8 parts built** (since run 30); run
38 closes T-231, T-239, T-241, T-242 and most of T-235 (codes, sessions and windows shared by
the replicas); the report widget stays off (P-204) until the visit map (T-325), the replica check
on staging (T-326), measured limits (T-232 to T-234) and P-202, P-203. C-4: plan limits hold
under races, except typed copies (T-319).

Full build-server check (`scripts/buildbox/check.sh` with `E2E=both`, key `integ38`) on
`4fd991f2` (the three cards; `main`'s code equals it, the later commits change only a chart value
and its comment): **every step passed in one call** (`=== ALL 0`;
`integ38-tmp/check1.log`).

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 37 (`a807068f`) | 2418 / 0 / 9 (855 + 1383 + 180) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser 240 passed, 3 skipped; smoke 59 |
| run 38 (`4fd991f2`) | **2460 / 0 / 9** (867 + 1413 + 180) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser **241 passed**, 3 skipped; smoke **59** |

The workspace count is the workspace without `ruum-dbengine` and `ruum-core` (867), `ruum-core`
(1413) and `ruum-dbengine` (180). The test kit passes on memory (101 tests) and on Postgres (101
tests, 0 operations without a case), both with `RUUM_REQUIRE_IMPLEMENTED=1`. fmt and clippy
(`-D warnings`) are clean.

- **Strict mutation check**: the sharded `nightly` on `integ38/gw-shared` at `4fd991f2` (run
  50511840083, strict, the final code): dbengine 186, runtime 75, telemetry 56, rest 52,
  databases 47, core 43, apps 39, issues 34, apps-binding 33, databases-query 27, apps-roles 25:
  **617 of 617 KILLED**, no SKIP, BROKEN, AMBIGUOUS or SURVIVED (the 4 new PLAN-2 and the 14 new
  GW-SHARED mutations included). Longest shard: rest about 2 h 27 min.
- **Mutation patterns**: **617** (599 of run 37, 4 of PLAN-2, 14 of GW-SHARED; 9 G-4 mutations
  moved with the gateway code); `mutation_check.sh --check-patterns`: all match once.
- **Migrations**: `0044` and `0045`; the files are `0001` to `0045`, dense, no duplicates.
- **`deploy/staging/tests/run.sh`** on the Mac: all passed (1758 `ok` lines, 0 failed) on
  `4fd991f2` and on `a94bd5e5`.
- **GitHub CI**: `integ38/plan-2` ci 50510766578, `integ38/report-4` ci 50510793050: green at the
  first attempt; `integ38/gw-shared` ci 50517136674 on `a94bd5e5`: green (ci 50512084114 on
  `307e5fa0` failed in "staging as code": the chart test found the role's secret no more, fixed by
  a shorter comment). Images green on every branch. The tenant isolation job and the three
  permission shards passed on all three.
- **gitleaks**: 0 leaks on `origin/main..integ38/plan-2` (5 commits), `..integ38/report-4` (14)
  and `..integ38/gw-shared` (21).

## Checks (2026-12-19 to 12-22, `main` after the integration of run 37, on the build server)

`main` was `1dcc708f`: then `s3/int-cold` (no rebase needed, `887ccfa4`), then `s3/plan-admin`
(clean rebase onto it, `a807068f`), then the documentation; linear. **No migration** (the files
stay `0001` to `0043`). One additive contract change: `setTenantPlan` and its schemas in
`contracts/admin/openapi.yaml`, and `413` on both console writes; `contracts/openapi.yaml` is
unchanged. No new setting, no new secret. Details: `docs/digests/2026-12-22-run37.md`; new
backlog rows: `docs/backlog/2026-12-22-run37.md` (T-312 to T-318, P-229, P-230, M-231, M-232).

- **INT-COLD**: the internal gateway holds a bound call while the called app wakes, inside the
  call deadline of 30 s (held calls 16 per tenant, 128 in all, provisional). **Behaviour
  change**: a called app that refuses connections now gives `504` after the deadline instead of
  `502` at once. The release check's cold case needs `rtdeploy-caller` deployed again from
  `deploy/staging/testapps/node22-caller` (35 s client timeout; T-313).
- **PLAN-ADMIN**: a platform admin sets a space's plan on the Ruum-administraator page (reason
  in the space's activity log); a downgrade over a count is refused, other lower limits need a
  confirmation bound to the list shown. 16 new or changed `et` messages in state `machine`
  (listed in the digest for Astra).

Step 3 status after run 37 (`docs/STEP3.md` milestones): M1 and M2 done; apps calling apps: a
bound call to a sleeping app is held while it wakes (live proof after the test caller is
deployed again, T-313). **M3**: unchanged (the M3 benchmark over MCP is open, M-2b, P-173).
**M4**: **8 of 8 parts built** (unchanged since run 30); the end-to-end run with a real gateway
is open (T-241) and the report widget stays off (P-204); run 37 adds nothing to M4. C-4 gains the
plan control.

Full build-server check (`scripts/buildbox/check.sh`, key `integ37`) on `a807068f` (both cards;
`main`'s code equals it): every step passed, in two calls (the first call's SSH session died in
the browser e2e after every other step had passed; the e2e scripts ran again with
`ONLY_E2E=1 E2E=both`: **`=== ALL 0`**; `integ37-tmp/check1.log`, `check2-e2e.log`).

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 36b (`14d5d125`) | 2398 / 0 / 9 (847 + 1371 + 180) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser 238 passed, 3 skipped; smoke 59 |
| run 37 (`a807068f`) | **2418 / 0 / 9** (855 + 1383 + 180) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser **240 passed**, 3 skipped; smoke **59** |

The workspace count is the workspace without `ruum-dbengine` and `ruum-core` (855), `ruum-core`
(1383) and `ruum-dbengine` (180). The test kit passes on memory (101 tests) and on Postgres (101
tests, 0 operations without a case), both with `RUUM_REQUIRE_IMPLEMENTED=1`. fmt and clippy
(`-D warnings`) are clean.

- **Strict mutation check**: the sharded `nightly` on `integ37/plan-admin` at `a807068f` (run
  50455989173, strict, the final code): dbengine 172, runtime 75, telemetry 56, rest 49,
  databases 47, core 42, apps 39, issues 34, apps-binding 33, databases-query 27, apps-roles 25:
  **599 of 599 KILLED**, no SKIP, BROKEN, AMBIGUOUS or SURVIVED. Longest shard: rest about
  2 h 11 min.
- **Mutation patterns**: **599** (593 of run 36b and 6 of INT-COLD, `runtime-internal-*`;
  PLAN-ADMIN added none, T-318).
- **Migrations**: none; the files stay `0001` to `0043`, dense, no duplicates.
- **`deploy/staging/tests/run.sh`** on the Mac on `a807068f`: all passed (1719 `ok` lines, 0
  failed).
- **Kimi**: INT-COLD independent review APPROVE on `69fa9fe8` (the fix `887ccfa4` adds only a test
  and a mutation); PLAN-ADMIN re-check APPROVE on `af96ee8f` (the digest's "Reviews").
- **GitHub CI**: `integ37/int-cold` ci 50455956706 and images 50455956742, `integ37/plan-admin` ci
  50455975282 and images 50455975237: all green at the first attempt. The tenant isolation job
  and the three permission shards passed.
- **gitleaks**: 0 leaks on `origin/main..integ37/int-cold` (3 commits) and
  `origin/main..integ37/plan-admin` (9 commits).

## Checks (2026-12-18 to 12-21, `main` after the integration of run 36b, on the build server)

`main` was `02bc6440`: then `s3/prev-start` (no rebase needed, `8d50e009`), then `s3/sweep-fix`
(clean rebase onto it, plus five commits of the integration for the Kimi re-checks, `14d5d125`),
then the documentation; linear. **No migration** (the files stay `0001` to `0043`). No contract
change, no new setting of `ruum-server`, no new secret. `ruum-server registry-sweep` now prints
the failed deletes and exits non-zero on them; the sweep report has a new field `delete_failed`.
Details: `docs/digests/2026-12-21-run36b.md`; new backlog rows: `docs/backlog/2026-12-21-run36b.md`
(T-307 to T-311, P-225, P-226, M-227, M-228).

Step 3 status after run 36b (`docs/STEP3.md` milestones): M1 and M2 done (on staging, new node22
previews and publishes start again after this release, and the image sweep reclaims again).
**M3**: unchanged (the M3 benchmark over MCP is open, M-2b, P-173). **M4**: **8 of 8 parts
built** (unchanged since run 30); the end-to-end run with a real gateway is open (T-241) and the
report widget stays off (P-204); run 36b adds nothing to M4.

Full build-server check (`scripts/buildbox/check.sh` with `E2E=both`, key `integ36b`) on
`14d5d125` (both cards and the integration's Kimi fixes; `main`'s code equals it): **`=== ALL 0`**
in one call (about 3 hours, on power; `integ36b-tmp/check3.log`).

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 36 (`a091529d`) | 2376 / 0 / 9 (839 + 1357 + 180) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser 238 passed, 3 skipped; smoke 59 |
| run 36b (`14d5d125`) | **2398 / 0 / 9** (847 + 1371 + 180) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser **238 passed**, 3 skipped; smoke **59** |

The workspace count is the workspace without `ruum-dbengine` and `ruum-core` (847), `ruum-core`
(1371) and `ruum-dbengine` (180). The test kit passes on memory (101 tests) and on Postgres (101
tests, 0 operations without a case), both with `RUUM_REQUIRE_IMPLEMENTED=1`. fmt and clippy
(`-D warnings`) are clean.

- **Strict mutation check**: the sharded `nightly` on `integ36b/sweep-fix` at `14d5d125` (run
  50399055230, strict, the final code): dbengine 172, runtime 69, telemetry 56, rest 49,
  databases 47, core 42, apps 39, issues 34, apps-binding 33, databases-query 27, apps-roles 25:
  **593 of 593 KILLED**, no SKIP, BROKEN, AMBIGUOUS or SURVIVED (the two new PREV-START
  mutations included). Longest shard: telemetry about 2 h 6 min.
- **Mutation patterns**: **593** (591 of run 36 and 2 of PREV-START:
  `runtime-run-token-preview-stages`, `runtime-run-token-release-window`; the pattern of
  `runtime-run-token-renews-retired` follows the new code; SWEEP-FIX added none).
- **Migrations**: none; the files stay `0001` to `0043`, dense, no duplicates.
- **`deploy/staging/tests/run.sh`** on the Mac on `14d5d125`: all passed (1719 `ok` lines, 0
  failed). The real zot test `registry-e2e.sh` passed on the SWEEP-FIX card's build-server key
  (with the new sweep check); the integration's Kimi fixes did not touch it.
- **Kimi**: PREV-START independent review APPROVE on `8d50e009`; SWEEP-FIX round 9 APPROVE on `14d5d125` (the digest's "Reviews").
- **GitHub CI**: `integ36b/prev-start` ci 50309932334 and images 50309932325: green at the first
  attempt; `integ36b/sweep-fix` ci 50328435273: the first attempt failed only in a load-flaky
  gateway test (`a_cold_start_is_held_until_the_app_listens`, 404 instead of 200; T-88/T-76
  family, no card file), the rerun of the failed jobs passed; images 50328435116 green. The
  tenant isolation job and the three permission shards passed.
- **gitleaks**: 0 leaks on `origin/main..integ36b/sweep-fix` (10 commits).

## Checks (2026-12-17 to 12-20, `main` after the integration of run 36, on the build server)

`main` was `9c4bf61d`: then `s3/ops-8` (no rebase needed, `87d9280e`), then `s3/rt-token` (clean
rebase, `9788456e`), then `s3/reg-cap` (clean rebase, `a091529d`), then the documentation;
linear, no integration code change. **Migration 0043** (`0043_app_deployment_image_swept.sql`,
two nullable columns, expand only; the files are `0001` to `0043`). Contract text only (REG-CAP:
descriptions and one added `409` response of `restoreVersion`). New settings of `ruum-server`:
`RUUM_BUILD_SWEEP_USER` and `RUUM_BUILD_SWEEP_PASSWORD_FILE` (node22 deployments stay off without
them); new staging secret `STG_REGISTRY_SWEEP_PASSWORD` (generated by `secrets-init.sh`), Secret
`ruum/ruum-registry-sweep`, registry user `ruum-sweep`; new command
`ruum-server registry-sweep [<tenant>]`. Details: `docs/digests/2026-12-20-run36.md`; new backlog
rows: `docs/backlog/2026-12-20-run36.md`. **Closed**: T-277 (in code; the live proof is the first
release's runtime API check), T-287 and I613-4.

Step 3 status after run 36 (`docs/STEP3.md` milestones): M1 and M2 done (on staging, node22
images are now bounded and erased, and a sandbox older than 15 minutes keeps a valid workload
token). **M3**: unchanged (the M3 benchmark over MCP is open, M-2b, P-173). **M4**: **8 of 8
parts built** (unchanged since run 30); the end-to-end run with a real gateway is open (T-241)
and the report widget stays off (P-204); run 36 adds nothing to M4.

Full build-server check (`scripts/buildbox/check.sh` with `E2E=both`, key `integ36`) on the
stacked tip `a091529d`; `main`'s code equals it. The SSH connection dropped in `testkit-postgres`,
so the test kit on Postgres and the e2e scripts ran again in a second call on the same tree.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 35 (`8193d6fc`) | 2322 / 0 / 9 (807 + 1335 + 180) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser 238 passed, 3 skipped; smoke 59 |
| run 36 (`a091529d`) | **2376 / 0 / 9** (839 + 1357 + 180) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser **238 passed**, 3 skipped; smoke **59** |

The test kit passes on memory (101 tests) and on Postgres (101 tests, 0 operations without a case). fmt and clippy
(`-D warnings`) are clean.

- **Strict mutation check**: the sharded `nightly` on `integ36/reg-cap` at `a091529d` (run
  50227252452, strict): dbengine 172, runtime 67, telemetry 56, rest 49, databases 47, core 42,
  apps 39, issues 34, apps-binding 33, databases-query 27, apps-roles 25: **591 of 591 KILLED**,
  no SKIP, BROKEN, AMBIGUOUS or SURVIVED. Longest shard: runtime about 2 h 21 min.
- **Mutation patterns**: all **591** match their files as they must (587 + 4 of RT-TOKEN).
- **`deploy/staging/tests/run.sh`** on the Mac on the stacked tree: all passed (1719 `ok` lines).
- **GitHub CI**: `integ36/ops-8` ci 50225422446 and images 50225421921, `integ36/rt-token` ci
  50225426088 and images 50225426162, `integ36/reg-cap` ci 50225431143 and images 50225431093:
  all green at the first attempt.
- **gitleaks**: 0 leaks on `origin/main..integ36/reg-cap` (16 commits).

## Checks (2026-12-16 to 12-19, `main` after the integration of run 35, on the build server)

`main` was `7c4658b0`: then `s3/test-8` (no rebase needed, `06fd3b90`), then `s3/apps-stg`
(clean rebase, `8193d6fc`), then the documentation; linear, no integration code change. **No
migration** (the files stay `0001` to `0042`). No contract change, no new setting of
`ruum-server`, no new secret. `status.sh --checks` now sets `RUUM_STAGING_SMOKE_NODE22_READY=1`.
The cluster registry keeps manifests without a tag (retention policy). Details:
`docs/digests/2026-12-19-run35.md`; new backlog rows: `docs/backlog/2026-12-19-run35.md`.
**Closed**: T-281, T-284; the short-claim items of T-282; the DNS part of T-283. **Prepared**:
T-280 (open until a release passes the node22 and sandbox checks). **Raised**: I613-4 as T-287,
the next card.

Step 3 status after run 35 (`docs/STEP3.md` milestones): M1 and M2 done (on staging, M2 works
again once the person deploys the smoke app after the release). **M3**: unchanged (the M3
benchmark over MCP is open, M-2b, P-173). **M4**: **8 of 8 parts built** (unchanged since run
30); the end-to-end run with a real gateway is open (T-241) and the report widget stays off
(P-204); run 35 adds nothing to M4.

Full build-server check (`scripts/buildbox/check.sh` with `E2E=both`, key `integ35`) on the
stacked tip `8193d6fc`; `main`'s code equals it. The SSH connection dropped in the browser
end-to-end step, so the e2e scripts ran again in a second call on the same tree.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 34 (`544384d7`) | 2317 / 0 / 9 (807 + 1330 + 180) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser 238 passed, 3 skipped; smoke 59 |
| run 35 (`8193d6fc`) | **2322 / 0 / 9** (807 + 1335 + 180) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser **238 passed**, 3 skipped; smoke **59** |

The test kit passes on memory (101 tests) and on Postgres (101 tests, 0 operations without a case). fmt and clippy
(`-D warnings`) are clean.

- **Strict mutation check**: the sharded `nightly` on `integ35/apps-stg` at `8193d6fc` (run
  49921307477, strict): dbengine 172, runtime 63, telemetry 56, rest 49, databases 47, core 42,
  apps 39, issues 34, apps-binding 33, databases-query 27, apps-roles 25: **587 of 587 KILLED**,
  no SKIP, BROKEN, AMBIGUOUS or SURVIVED. Longest shard: telemetry 2 h 12 min. The scheduled
  nightly of `main` at `7c4658b0` (run 49808110822) had failed in the runtime shard with no log
  kept (T-292); the runtime shard passed here in 1 h 38 min.
- **Mutation patterns**: all **587** match their files as they must (583 + 4 of APPS-STG).
- **`deploy/staging/tests/run.sh`** on the Mac on the stacked tree: all passed (1623 `ok` lines).
- **GitHub CI**: `integ35/test-8` ci 49916248337 (attempt 2; attempt 1 failed only in "staging as
  code" on the OpenTofu provider registry, infra) and images 49916248295; `integ35/apps-stg` ci
  49916256813 and images 49916256506: all green.
- **gitleaks**: 0 leaks on `origin/main..integ35/apps-stg` (7 commits).

## Checks (2026-12-16 to 12-18, `main` after the integration of run 34, on the build server)

`main` was `308e9712`: then `s3/test-7` (no rebase needed, `54e99954`), then `s3/g-3d` (clean
rebase, `22a4af31`), then `s3/rt-deploy` (clean rebase, `544384d7`), then the documentation;
linear, no integration code change. **No migration** (the files stay `0001` to `0042`).
Contract: text only (`contracts/apps/README.md`, T-274). New optional settings:
`RUUM_RUNTIME_CALL_STATUS_AFTER` (runtime API) and `RUUM_KUBE_INTERNAL_GATEWAY` (ruum-server).
New staging secret: `STG_RUUM_WORKLOAD_TOKEN_KEY` (made by `secrets-init.sh`). Details:
`docs/digests/2026-12-18-run34.md`; new backlog rows: `docs/backlog/2026-12-18-run34.md`.
**Closed**: T-264, T-266, T-268, T-269, T-270, T-271, T-272, T-274; T-267 items 1 to 3; T-273
items 3 and 4. **T-253 stays open** until the binding path passes once on staging.

Step 3 status after run 34 (`docs/STEP3.md` milestones): M1 and M2 done. **M3**: unchanged (the
M3 benchmark over MCP is open, M-2b, P-173). **M4**: **8 of 8 parts built** (unchanged since run
30); the end-to-end run with a real gateway is open (T-241) and the report widget stays off
(P-204); run 34 adds nothing to M4. Not in a milestone: apps calling apps is complete in code for
HTTP within one tenant and goes to staging with the next release; the end-to-end proof waits for
the person's test apps (T-253).

Full build-server check (`scripts/buildbox/check.sh` with `E2E=both`, key `integ34`) on the
stacked tip `544384d7`; `main`'s code equals it. The SSH connection dropped in the Postgres test
kit, so that step and the e2e scripts ran again in a second call on the same tree.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 33 final (`53b35c70`) | 2308 / 0 / 9 (800 + 1328 + 180) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser 238 passed, 3 skipped; smoke 59 |
| run 34 (`544384d7`) | **2317 / 0 / 9** (807 + 1330 + 180) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser **238 passed**, 3 skipped; smoke **59** |

The test kit passes on memory (101 tests) and on Postgres (101 tests, 0 operations without a case). fmt and clippy
(`-D warnings`) are clean.

- **Strict mutation check**: the sharded `nightly` on `integ34/rt-deploy` at `544384d7` (run
  49728473154, strict): dbengine 172, runtime 63, telemetry 56, databases 47, rest 45, core 42,
  apps 39, issues 34, apps-binding 33, databases-query 27, apps-roles 25: **583 of 583 KILLED**,
  no SKIP, BROKEN, AMBIGUOUS or SURVIVED. Longest shard: runtime 2 h 14 min.
- **Mutation patterns**: all **583** match their files as they must.
- **`deploy/staging/tests/run.sh`** on the Mac on the stacked tree: all passed (1568 `ok` lines).
- **GitHub CI**: `integ34/test-7` ci 49724352086 and images 49724352145, `integ34/g-3d` ci
  49724356732 and images 49724356930, `integ34/rt-deploy` ci 49724363033 and images 49724362920:
  all green, no rerun.
- **gitleaks**: 0 leaks on `origin/main..integ34/rt-deploy` (10 commits).

## Checks (2026-12-15 to 12-17, `main` after the integration of run 33, on the build server)

`main` was `96c9e08d`: then `s3/test-6` (no rebase needed) with one integration commit (the 320 px
members page, `374afd6f`), then `s3/rt-gate` (clean rebase, `0f47510f`), then `s3/g-3c` (rebase
with four "both sides added" conflicts) with one integration commit (three G-3c tests send from
the caller's own sandbox, `53b35c70`), then the documentation; linear. **No migration** (the files
stay `0001` to `0042`). Contract: additive (`ins` in `contracts/apps/delegated-token.schema.json`,
the new `contracts/apps/binding-token.schema.json`, description text in
`contracts/apps/runtime.openapi.yaml`). Details: `docs/digests/2026-12-17-run33.md`; new backlog
rows: `docs/backlog/2026-12-17-run33.md`. **T-252 is closed.**

Step 3 milestones (`docs/STEP3.md`): M1 and M2 done. **M3**: unchanged (the M3 benchmark over
MCP is open, M-2b, P-173). **M4**: **8 of 8 parts built** (unchanged since run 30); the
end-to-end run with a real gateway is open (T-241) and the report widget stays off (P-204); run
33 adds nothing to M4. Not in a milestone: apps calling apps now has its gate (RT-GATE) and the
safe subset of the internal gateway follow-ups (G-3c); the runtime API is deployed once T-253 is
done.

Full build-server check (`scripts/buildbox/check.sh` with `E2E=both`, key `integ33`) on the G-3c
tip before the integration's test fix (`f8da6fae`, all three cards stacked), then clippy and the
workspace again on the final code (`53b35c70`). `main`'s code equals `53b35c70`; the docs commit
after it changes no code.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 32 final (`db82af19`) | 2277 / 0 / 9 (772 + 1325 + 180) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser 238 passed, 3 skipped; smoke 59 |
| all three cards stacked (`f8da6fae`) | 2305 / **3** / 9 (797 + 1328 + 180; the 3 failures: G-3c tests sending from `127.0.0.1`, refused by RT-GATE's check; fixed on `53b35c70`) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser **238 passed**, 3 skipped; smoke **59** |
| the final code (`53b35c70`) | **2308 / 0 / 9** (800 + 1328 + 180; the workspace part and clippy run again, `ruum-runtime-api` 41 of 41 in `t6_world`) | (as above: no change outside `t6/calls.rs`) | | | | |

The test kit passes on memory and Postgres (101 tests each, 0 operations without a case). fmt and
clippy (`-D warnings`) are clean on both tips.

- **Strict mutation check**: the sharded `nightly` on `integ33/g-3c` at `53b35c70` (run 49613241589, strict, the final code): dbengine 171, rest 79, databases 70, runtime 61, telemetry 56, core 42, apps 39, apps-binding 33, apps-roles 25: **576 of 576 KILLED**, no SKIP, AMBIGUOUS or SURVIVED (`runtime-docker-internal` killed, T-261). Longest shards: databases 2 h 54 min, rest 2 h 45 min (T-270); apps went from 3 h 56 min to 1 h 26 min, apps-binding 1 h 2 min, apps-roles 50 min (T-263). A first dispatch on `f8da6fae` was cancelled when the 3 test failures showed.
- **Mutation patterns** (T-262, new CI step): all **576** mutations match their files as they
  must (558 of run 32, 6 of RT-GATE, 12 of G-3c).
- **Visual tests** (mock UI, the build server): the whole `visual` project, 199 passed, on TEST-6
  with the integration's CSS fix; no reference image changed.
- **Migrations**: none in run 33; the files are `0001` to `0042`, dense, no duplicates.
- **`deploy/staging/tests/run.sh`** on the Mac on the stacked tree: all passed (1488 `ok` lines,
  0 failed), with the new `runtime-network.sh` guard and its self-test.
- **GitHub CI**: `integ33/test-6` ci 49605945025 and images 49605945517 green on `374afd6f`
  (the browser e2e job passes, with the 320 px fix); `integ33/rt-gate` ci 49605953059 and images
  49605952711 green on `0f47510f`; `integ33/g-3c` ci 49605960089 on `f8da6fae` failed in the unit
  tests (the 3 tests above), ci 49613148890 and images 49613148654 green on `53b35c70`.
- **gitleaks**: 0 leaks on `origin/main..integ33/g-3c` (11 commits).

## Checks (2026-12-13 to 12-16, `main` after the integration of run 32, on the build server)

`main` was `2d086bc7`: then `s3/pubq-2` (no rebase needed, fast-forward to `ee829796`), then
`s3/b-3b-r1` (clean rebase onto PUBQ-2) with the integration's commits (migration renamed to
0042, the notes of the second B-3b review, two mutation pattern fixes of T-262; `db82af19`), then
the documentation; linear. Two migrations: **0041** (`0041_public_query_limits.sql`, PUBQ-2) and
**0042** (`0042_app_api_bindings.sql`, B-3b). Contract: additive (`issueBindingToken` in
`contracts/apps/runtime.openapi.yaml`, the `api` description of `user-token.schema.json`, the
`_` rule in the description of `app.schema.json`). Details: `docs/digests/2026-12-16-run32.md`;
new backlog rows: `docs/backlog/2026-12-16-run32.md`.

Step 3 milestones (`docs/STEP3.md`): M1 and M2 done. **M3**: unchanged (the M3 benchmark over
MCP is open, M-2b, P-173). **M4**: **8 of 8 parts built** (unchanged since run 30); the
end-to-end run with a real gateway is open (T-241) and the report widget stays off (P-204). Not
in a milestone: PUBQ-2 (the V-1b follow-ups T-249, T-250 and the public part of T-247) and B-3b
with G-3 (apps calling apps, design 9.10) are merged; B-3b needs the runtime API, which is
deployed nowhere yet (T-252, T-253).

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 31 final (`fbcf07ac`) | 2244 / 0 / 9 | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser 238 passed, 3 skipped; smoke 59 |
| PUBQ-2 (`ee829796`) | 2257 / 1 / 9 (the one failure: the flaky unit test T-260, passed three times on rerun) | 520 passed | 2720 passed | 102 planned / 50 passed, 52 planned | 112 | browser 238 passed, 3 skipped |
| B-3b with G-3, the final code (`eae26e6d`; `db82af19` changes only a mutation script) | **2277 / 0 / 9** (772 + 1325 + 180) | **520 passed** | **2720 passed** | 102 planned / **50 passed**, 52 planned | 112 | browser **238 passed**, 3 skipped; smoke **59** |

The test kit passes on memory and Postgres (101 tests each, 0 operations without a case).

- **Strict mutation check**: the sharded `nightly` on `291f0659` (run 49211278910, strict): core
  42, rest 79, databases 70, apps 97 KILLED; dbengine 170 of 171 and runtime 41 of 43 (one
  mutation pattern hit PUBQ-2's new `begin` first, one no longer matched B-3b's filter: both
  patterns fixed, T-262; `runtime-docker-internal` is the flake T-261); telemetry stopped on the
  runner's `apt` (infra). Named runs on the fixed heads killed the three (49232263579,
  49247186224) and all 56 telemetry mutations (49240151412): **558 of 558** killed
  on the final code.
- **Migrations**: two in run 32; the files are `0001` to `0042`, dense, no duplicates; expand only
  (a new table; a relaxed check constraint; the previous release neither reads the table nor
  writes `api` rows).
- **`deploy/staging/tests/run.sh`** on the Mac: 1470 passed, 0 failed (PUBQ-2 and B-3b trees).
- **GitHub CI**: `integ32/pubq-2` ci 49195102350 and images 49195102262 green on `ee829796`;
  `integ32/b-3b` ci 49247158919 and images 49247158938 green on `db82af19`.

## Checks (2026-12-13 to 12-15, `main` after the integration of run 31, on the build server)

`main` was `d453e8f6`: then `s3/w-3c-r4` (no rebase needed, fast-forward to `d2dc2c7a`), then
`s3/v-1b` (clean rebase onto W-3c, `462b9831`) with the integration's W3C-1 commits (`bfa913dd`,
`fbcf07ac`), then the documentation; linear. One migration: **0040** (`0040_auto_rollback.sql`,
W-3c). Contract: additive (`queryPublicDatabase`, `database` items of a publication, the W3C-1
descriptions and the `409` of `updateAppSettings`). Details: `docs/digests/2026-12-15-run31.md`;
new backlog rows: `docs/backlog/2026-12-15-run31.md`.

Step 3 milestones (`docs/STEP3.md`): M1 and M2 done. **M3**: unchanged (the M3 benchmark over
MCP is open, M-2b, P-173). **M4**: **8 of 8 parts built** (unchanged since run 30); the
end-to-end run with a real gateway is open (T-241) and the report widget stays off (P-204). Not
in a milestone: W-3c (the last open part of "Deploy, publish, roll back") and V-1b (the database
part of V-1) are merged.

Full build-server checks (`scripts/buildbox/check.sh`) on each tip. The V-1b check ran in two
parts (the session of the first part ended during the test kit; the test kit and the browser
e2e were run again on the same tree).

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 30 final (`21d196db`) | 2171 / 0 / 9 | 517 passed | 2704 passed | 99 planned / 47 passed, 52 planned | 112 | browser 238 passed, 3 skipped; smoke 59 |
| W-3c (`d2dc2c7a`) | 2232 / 0 / 9 (758 + 1294 + 180) | 517 passed | 2704 passed | 99 planned / 47 passed, 52 planned | 112 | browser 238 passed, 3 skipped |
| V-1b with W3C-1, the final code (`fbcf07ac`) | **2244 / 0 / 9** (761 + 1303 + 180) | **520 passed** | **2720 passed** | 102 planned / **50 passed**, 52 planned | 112 | browser **238 passed**, 3 skipped |

The test kit passes on memory and Postgres (101 tests each, 0 operations without a case).

- **Strict mutation check**: the sharded `nightly` on `integ31/v-1b` at `fbcf07ac` (run 49096029908, strict): core 42, runtime 38, dbengine 165, telemetry 55, databases 70, apps 95, rest 76 KILLED (**541 of 541**, none survived or skipped; V-1b adds 5 mutations). An earlier run on `bfa913dd` (49083893385) killed all of six shards; its `rest` shard stopped at the baseline only because `principal_paths.json` was not yet regenerated.
- **Migrations**: one in run 31 (`0040_auto_rollback.sql`); the files are `0001` to `0040`, dense,
  no duplicates; expand only (two new tables; the previous release does not read them).
- **`deploy/staging/tests/run.sh`** on the Mac (V-1b tree): 1470 passed, 0 failed.
- **GitHub CI**: `integ31/w-3c-r4` ci 49072938683 and images 49072938763 green; `integ31/v-1b`
  ci 49086615953 and images 49086615941 green on `fbcf07ac` (the run on `bfa913dd` failed only
  because `principal_paths.json` was not yet regenerated; fixed in `fbcf07ac`).

## Checks (2026-12-12 to 12-14, `main` after the integration of run 30, on the build server)

`main` was `a428fb23`: then `ui/u-4b` (no rebase needed, fast-forward to `21d196db`), then the
documentation; linear. No migration, no contract change. Not merged: W-3c (`s3/w-3c-r3`,
backlog T-246). Details: `docs/digests/2026-12-14-run30.md`; new backlog rows:
`docs/backlog/2026-12-14-run30.md`.

Step 3 milestones (`docs/STEP3.md`): M1 and M2 done. **M3**: unchanged (the M3 benchmark over
MCP is open, M-2b, P-173). **M4**: **8 of 8 parts built** (X-1, X-2, G-2, O-3b, O-3a, U-4a, G-4
and U-4b); the end-to-end run with a real gateway is open (T-241) and the report widget stays off
(P-204).

Full build-server check (`scripts/buildbox/check.sh` with `E2E=both`) on the U-4b tip (the final
code; the docs commit changes no code). U-4b changes no Rust.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 29 final (`a428fb23`) | 2171 / 0 / 9 | 517 passed | 2704 passed | 99 planned / 47 passed, 52 planned | 112 | browser 236 passed, 3 skipped; smoke 59 |
| U-4b, the final code (`21d196db`) | **2171 / 0 / 9** (732 + 1259 + 180) | **517 passed** | **2704 passed** | 99 planned / 47 passed, 52 planned | 112 | browser **238 passed**, 3 skipped; smoke **59** |

The test kit passes on memory and Postgres (101 tests each, 0 operations without a case).

- **Strict mutation check**: the sharded `nightly` on `integ30/u-4b` (run 49009553427, strict): core 39, runtime 38, dbengine 165, telemetry 55, databases 70, apps 95, rest 74 KILLED (**536 of 536**, none survived or skipped; U-4b changes no Rust, so this is the run 29 code with the T-240 fix).
- **Migrations**: none in run 30; the files stay `0001` to `0039`, dense, no duplicates.
- **`deploy/staging/tests/run.sh`** on the Mac: 1470 passed, 0 failed.
- **Web** (build server): lint 0 errors (et: 1787 `agent-reviewed`, 122 `machine`, 0 errors),
  build and e2e typecheck ok, Vitest 768 of 768 on an idle server (runs under load had timing
  failures in unrelated flow tests).
- **GitHub CI**: `integ30/u-4b` ci 49009534228 and images 49009534093, green on the first
  attempt.

## Checks (2026-12-12 to 12-13, `main` after the integration of run 29, on the build server)

`main` was `027efb40`: then `ops/ops-7` (no rebase, `b2815d21`), `s3/g-4-r2` (clean rebase onto
OPS-7, `26739e45`), then two integration commits: the mutation `telemetry-raw-copy-shred`, which
had become equivalent with T-183 (T-240, `integ29/mutation-fix`), and the documentation; linear.
No migration. Not merged: W-3c (`s3/w-3c-r2`, backlog T-237). Details:
`docs/digests/2026-12-13-run29.md`; new backlog rows: `docs/backlog/2026-12-13-run29.md`.

Step 3 milestones (`docs/STEP3.md`): M1 and M2 done. **M3**: unchanged (the M3 benchmark over
MCP is open, M-2b, P-173). **M4**: **7 of 8 parts** (X-1, X-2, G-2, O-3b, O-3a, U-4a and G-4);
U-4b is open and the report widget stays off. Not in a milestone: OPS-7 merged.

Full build-server check (`scripts/buildbox/check.sh`: fmt, clippy, workspace, the test kit on
both backends with `RUUM_REQUIRE_IMPLEMENTED=1`, browser e2e, and on the G-4 tip also the Compose
smoke e2e) on each tip; every tip had its GitHub CI run green on the first attempt.

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 28 final (`027efb40`) | 2144 / 0 / 9 | 517 passed | 2704 passed | 99 planned / 47 passed, 52 planned | 112 | browser 236, smoke 59 |
| OPS-7 (`b2815d21`) | **2144 / 0 / 9** (717 + 1247 + 180) | **517 passed** | **2704 passed** | 99 planned / 47 passed, 52 planned | 112 | browser 236 passed, 3 skipped |
| G-4, the final code (`26739e45`) | **2171 / 0 / 9** (732 + 1259 + 180) | **517 passed** | **2704 passed** | 99 planned / 47 passed, 52 planned | 112 | browser 236 passed, 3 skipped; smoke 59 |

The test kit passes on memory and Postgres (101 tests each, 0 operations without a case).

- **Strict mutation check**: the sharded `nightly` on `integ29/g-4-r2` (run 48960278096, strict):
  core 39, runtime 38, dbengine 165, telemetry 54, databases 70, apps 95, rest 74 KILLED (535 of
  536); `telemetry-raw-copy-shred` SURVIVED (equivalent since T-183), fixed in the integration
  and KILLED on the build server together with `telemetry-erasure-only-keyed-apps` (T-240).
- **Migrations**: none in run 29; the files stay `0001` to `0039`, dense, no duplicates.
- **`deploy/staging/tests/run.sh`** on the Mac: 1469 passed, 0 failed on each tip.
- **Web** (local, final code): `tsc -b` clean, lint clean (et: 1531 `agent-reviewed`, 256
  `machine`, 0 errors), Vitest 745 of 747 in the full run under a load average of 44; the other
  2 passed when run again alone.
- **GitHub CI**: `integ29/ops-7` 48948343568 (images 48948343534), `integ29/g-4-r2` 48949579346
  (images 48949579342), `integ29/mutation-fix` 48976010466 (images 48976010550). OPS-7's T-222 fix held: no
  `PoolTimedOut` and no rerun on any of them.

## Checks (2026-12-12, `main` after the integration of run 28, on the build server)

`main` was `bab77f9c`: then `ops/ops-6-r2` (clean rebase, `24d0825c`), `s3/pubrole-1-r3` (clean
rebase, `72e18aa8`), `ui/u-4c-r1` (conflicts in `web/src/locales/et.json` and one import of
`AppPage.tsx`, `1c74e6ca`), then two integration commits: two mutation patterns that drifted
with PUBROLE-1 (T-228, `0bb5a4ad`) and the documentation; linear. No migration. Not merged: G-4
(`s3/g-4`) and W-3c (`s3/w-3c`), backlog T-225 and T-226. Details:
`docs/digests/2026-12-12-run28.md`; new backlog rows: `docs/backlog/2026-12-12-run28.md`.

Step 3 milestones (`docs/STEP3.md`): M1 and M2 done. **M3**: unchanged (the M3 benchmark over
MCP is open, M-2b, P-173). **M4**: unchanged at 6 of 8 parts (X-1, X-2, G-2, O-3b, O-3a, U-4a);
G-4 is built but not accepted (T-225), U-4b is open. Not in a milestone: OPS-6, PUBROLE-1 and
U-4c merged.

Full build-server check (`scripts/buildbox/check.sh`: fmt, clippy, workspace, the test kit on
both backends with `RUUM_REQUIRE_IMPLEMENTED=1`, browser and Compose e2e) on each tip; every tip
had its GitHub CI run green (run IDs below).

| Tip | Workspace (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| run 27 final (`61993f85`) | 2136 / 0 / 9 | 516 passed | 2704 passed | 99 planned / 47 passed, 52 planned | 112 | browser 236, smoke 59 |
| OPS-6 (`24d0825c`) | 2135 / **1** / 9 (T-224, the timing test; it passed in both later checks) | 516 passed | 2704 passed | 99 planned / 47 passed | 112 | browser 236, smoke 59 |
| PUBROLE-1 (`72e18aa8`) | **2144 / 0 / 9** (717 + 1247 + 180) | **517 passed** (517 checks) | **2704 passed** | 99 planned / 47 passed, 52 planned | 112 | browser 236 passed, 3 skipped; smoke 59 |
| final code, U-4c and the mutation fix (`0bb5a4ad`) | **2144 / 0 / 9** (717 + 1247 + 180) | **517 passed** (517 checks) | **2704 passed** | 99 planned / 47 passed, 52 planned | 112 | browser 236 passed, 3 skipped; smoke 59 |

The test kit passes on memory and Postgres (101 tests each, 0 operations without a case).

- **Strict mutation check**: the sharded `nightly` on `integ28/u-4c-r1` at the final code (run
  48892212456, strict): apps 95, core 39, databases 70, runtime 38, telemetry 53, dbengine 149,
  rest 68 KILLED (512), none survived, skipped or broken. The first nightly on the U-4c tip (run
  48803484116, before the fix) had one SKIP and one BROKEN: both patterns drifted with PUBROLE-1
  (T-228); fixed, both KILLED on the build server and in the second nightly.
- **Migrations**: none in run 28; the files stay `0001` to `0039`, dense, no duplicates.
- **`deploy/staging/tests/run.sh`** on the Mac: 1447 passed, 0 failed on each tip (OPS-6,
  PUBROLE-1, final code).
- **Web** (local, final code): `tsc -b` clean, lint clean (et: 1531 `agent-reviewed`, 256
  `machine`, 0 errors) and Vitest **747 passed** (49 files; 742 in a first run while the staging
  tests loaded the Mac, 747 at the rerun).
- **GitHub CI**: `integ28/ops-6-r2` 48803055341 (attempt 3; attempts 1 and 2 were the T-222
  stall, 7 and 30 tests `PoolTimedOut`), `integ28/pubrole-1-r3` 48803049789, `integ28/u-4c-r1`
  48803054602 (at `1c74e6ca`) and 48886772137 (at `0bb5a4ad`).

## Checks (2026-12-11, `main` after the integration of run 27, on the build server)

`main` was `bf22084c`: then `ops/ops-5` (no rebase, `ea2638ba`), `s3/o-3a` (clean rebase,
migrations 0035 and 0036, `a700dc04`), `s3/w-3a-m` (generated files regenerated, migration 0035
-> 0037, `71ebf78d`), `s3/w-5-r2` (migration 0035 -> 0038, plus one integration fix: the gateway
test names W-3a-m's deployment fields, `e202e897`), `s3/v-1a-r2` (conflicts in `ci.yml`, the
planned event list, the apps route stubs, `services.rs`, `fixtures.rs`, `matrix.rs` and the MCP
tool count; migration 0035 -> 0039; plus one integration fix: the changes-feed test of the
generic shape picks a type that is still planned, `43e53c55`), `s3/m-2a` (clean rebase,
`8d95f99d`), `ui/u-4a` (clean rebase, `61993f85`), then two integration commits: two mutation
patterns that drifted (T-221) and the documentation; linear. Not merged: none. Details:
`docs/digests/2026-12-10-run27.md`; new backlog rows: `docs/backlog/2026-12-10-run27.md`.

Step 3 milestones (`docs/STEP3.md`): M1 and M2 done. **M3**: W-3a-m merged (migrations at
publish); the M3 benchmark over MCP is open (M-2b, P-173). **M4**: X-1, X-2, G-2, O-3b, O-3a and
U-4a merged (6 of 8 parts); G-4 and U-4b open. No operation of the contract is `planned` any more.

| Tip | Workspace (passed / failed / ignored, with `ruum-dbengine` and `ruum-core`) | Isolation (memory = Postgres) | Permission matrix (memory = Postgres) | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| O-3a (`a700dc04`) | **2057 / 0 / 9** (691 + 1186 + 180) | **499 passed, 16 planned** (515 checks) | **2624 passed, 80 planned** | **99 planned / 47 passed, 52 planned** | **112** | **browser 221 passed, 3 skipped; smoke PASSED 59 checks** |
| final code, U-4a (`61993f85`) | **2136 / 0 / 9** (715 + 1241 + 180) | **516 passed, 0 planned** (516 checks) | **2704 passed, 0 planned** | **99 planned / 47 passed, 52 planned** | **112** | **browser 236 passed, 3 skipped; smoke PASSED 59 checks** |

`cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --locked -- -D warnings`
clean on both tips; the test kit with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory and Postgres
(101 tests each, 0 operations without a case). The other tips were checked by their CI runs
(the same suites, the browser and Compose e2e included; one full build-server check takes about
2 h 10 min). Also:

- Strict mutation check: the sharded `nightly` on `integ27/u-4a-r3` (run 48706249216, strict, at
  `61993f85`): runtime 38, core 39, dbengine 149, telemetry 53, databases 70 KILLED; rest 67
  KILLED and 1 SURVIVED, apps 94 KILLED and 1 SKIP. Both were patterns that drifted with this
  run's cards, not holes in the code: `issues-closed-errors-never-regress` broke the overflow
  parent's check in `more_errors` (added by the O-3a review fixes before the checked one) and
  `apps-approval-agent-branch-skipped` no longer matched the agent branch W-3a-m extended. Both
  patterns fixed (`integ27/mutations`), KILLED on the build server and in the strict nightly 48728822936 on that branch (T-221: the overflow
  parent's check has no test).
- Migration order: `ruum-server migrate` on the build server (final code): a database at 0034
  (the staging state) applies 0035 to 0039; a fresh database applies 0001 to 0039; a rerun
  applies nothing; both schemas are the same (`pg_dump -s`, apart from its random `\restrict`
  token). No two migration files share a number.
- `deploy/staging/tests/run.sh` on the Mac (final code): 1396 passed, 0 failed.
- Web (local, final code): `tsc -b`, lint (et: **1393 `agent-reviewed`, 140 `machine`** (U-4a's
  `issues.*`), 0 errors) and Vitest **716 passed** (44 files).
- GitHub CI (all nine jobs green): `integ27/ops-5` 48697871375, `integ27/o-3a` 48697877654
  (attempt 2), `integ27/w-3a-m` 48697884694, `integ27/w-5-r2` 48702069711 (attempt 3),
  `integ27/v-1a-r3` 48706024864, `integ27/m-2a-r3` 48706029969 (attempt 3), `integ27/u-4a-r3`
  48706035639, `integ27/mutations` 48728810858 (attempt 2; attempt 1 was the T-220 `PoolTimedOut` flake). The red attempts were infra (an apt `403`, B-75),
  flakes (T-220) or the two semantic conflicts (M-191). With OPS-5 the isolation jobs take about
  16 to 25 minutes (84 to 92 before); no stray `500` in any permission matrix shard.

## Checks (2026-12-09, `main` after the integration of run 26, on the build server)

`main` was `d02349c7`: then the serde 1.0.230 bump (Cargo.lock only; 1.0.229 was yanked, so
cargo-deny was red everywhere), `s2/d-4` (no conflicts, `a644048b`), `s3/x-2` (rebased,
generated files only, migration 0032 -> 0033, `3fc3436d`), `s3/b-3a` with the card worktree's
unpushed review fix (rebased, migration 0038 -> 0034, `ec7db4aa`), then the documentation commit;
linear. **Not merged**: W-5 (T-196) and V-1a (rebased and checked as `integ26/v-1a`, `f15cf7de`,
green, then taken out of `main` after two high findings of a fresh Kimi pass, T-199).
New:
- D-4: `listDatabaseRestorePoints`, `createDatabaseRestorePoint`, `restoreDatabase` (new node
  and in place) on engine snapshots, no point-in-time restore until E-4, the 7-day retention
  sweep, 64 points per database; migration `0032_database_snapshot_retention.sql`.
- X-2: `createIssueRevealRequest`, `resolveIssueReceipt`, `decideIssueReveal` (actor
  `issue_receipt`), the hold that follows the issue, the reveal e-mail through the outbox;
  migration `0033_issue_receipts.sql`.
- B-3a: `listAppApiKeys`, `createAppApiKey`, `revokeAppApiKey` and the partner key check at the
  gateway; migration `0034_partner_key_lookup.sql`.

Step 3 milestones (`docs/STEP3.md`): M1 and M2 done; M3 as after run 25. **M4**: X-1, G-2, O-3b
and X-2 merged; O-3a, G-4 and U-4b open.

Details: `docs/digests/2026-12-09-run26.md`; new backlog rows: `docs/backlog/2026-12-09-run26.md`.

| Tip | Workspace (passed / failed / ignored, with `ruum-dbengine` and `ruum-core`) | Isolation (memory = Postgres) | Permission matrix (memory = Postgres) | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| D-4 (`a644048b`) | **2002 / 0 / 8** (675 + 1147 `ruum-core` + 180 `ruum-dbengine`) | **480 passed, 34 planned** | **2528 passed, 176 planned** | **99 planned / 47 passed, 52 planned** | **112** | **browser 221 passed, 3 skipped; smoke PASSED 59 checks** |
| X-2 (`3fc3436d`) | **2016 / 0 / 8** (676 + 1160 + 180) | **489 passed, 25 planned** | **2576 passed, 128 planned** | **99 planned / 47 passed, 52 planned** | **112** | **browser 221 passed, 3 skipped; smoke PASSED 59 checks** |
| final code, B-3a (`ec7db4aa`) | **2037 / 0 / 8** (689 + 1168 + 180) | **499 passed, 16 planned** (515 checks) | **2624 passed, 80 planned** | **99 planned / 47 passed, 52 planned** | **112** | **browser 221 passed, 3 skipped; smoke PASSED 59 checks** |
| V-1a, not merged (`f15cf7de`) | 2046 / 0 / 8 (690 + 1176 + 180) | 506 passed, 9 planned (515 checks) | 2656 passed, 48 planned | 99 planned / 47 passed, 52 planned | 112 | browser 221 passed, 3 skipped; smoke PASSED 59 checks |

`cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --locked -- -D warnings`
clean on every tip; the test kit with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory and Postgres
(99 tests each, 0 operations without a case). Also:

- Strict mutation check: the sharded `nightly` on `integ26/b-3a` (run 48274019691, strict, at `ec7db4aa`, the final code): runtime 38, telemetry 53, rest 61, dbengine 147, databases 70, apps 88, core 39: **496 mutations: 496 KILLED** (482 before). Attempt 1 had one SURVIVED in the dbengine shard (`dbengine-mask-copy-stats-kept`, code that no card of this run touched; KILLED on `integ26/v-1a` and in the rerun of the shard, attempt 2): a test that can pass empty, **T-201**. New and KILLED: `databases-restore-new-key`, `databases-restore-without-safety-point` (D-4); `issues-receipt-lookup-extra-column`, `issues-receipt-lookup-without-system-flag`, `issues-refused-field-asked-again`, `issues-value-in-reveal-event`, `issues-value-in-reveal-event-postgres` (X-2); `apps-api-key-tenant-filter-postgres` and six `gateway-partner-key-*` (B-3a; the two that edit the migration by path ran on the renumbered 0034 file). The other nightly jobs (security suites progress, staging e2e, backup restore test) were green. The V-1a tip also passed (run 48240738479: 500 of 500 KILLED, with four `publication-*`).
- Migration order: `ruum-server migrate` on the build server (final code): a fresh database applies 0001 to 0034; a database at 0031 (the staging state) applies 0032, 0033 and 0034; a rerun applies nothing; both schemas are the same (`pg_dump -s`). No two migration files share a number.
- `deploy/staging/tests/run.sh` on the Mac (D-4 tip, and the V-1a tip, which holds B-3a's grants
  change and only adds `ci.yml` lines): 1384 passed, 0 failed both times.
- Web (local, final tip): `tsc -b`, lint (et: **1393 `agent-reviewed`, 0 `machine`**, 0 errors) and `e2e:typecheck` pass; Vitest 693 passed (42 files) on the V-1a tip; on the final tip two full runs each failed one different flow test under a laptop load of 67 (T-138), both pass alone.
- GitHub CI: `integ26/b-3a` 48203017665 and `integ26/v-1a` 48203233866 green at the first
  attempt (all nine jobs; the final code is `integ26/b-3a`); `integ26/d-4` 48200081841 green at attempt 3; `integ26/x-2`
  48200379051 red in all three attempts, each time one or a few `500` answers in the Postgres
  permission matrix under load (`publishAppDeployment`, `setAppSecret`, `rotateAppSecret`,
  `deleteAppSecret`, `listDiffPlugins`), never the same check twice; every later tip that
  contains X-2 is green, and the build server's full check of the X-2 tip passed. The
  isolation job takes about 90 minutes since D-4 (48 before): **T-198**.

## Checks (2026-12-08, `main` after the integration of run 25b, on the build server)

`main` was `58167a18`: then the serde_json 1.0.157 bump (Cargo.lock only, RUSTSEC-2026-0649 and
-0650, taken from G-2's branch so that cargo-deny is green), `s3/o-3b` (no conflicts,
`bf010748`), `s3/g-2-r1` (rebased, conflicts with O-3b in `telemetry::query::install` and
`wiring.rs`, both sides kept; its own serde_json commit dropped as already applied, `b4a61f18`),
the Estonian commit (Astra's texts for three migration stage errors, five keys
`agent-reviewed`); linear. New:
- O-3b: the encrypted raw copy of `personal` values per end user, visit and UTC day (tenant key
  purpose `telemetry-raw`), stripped from every ordinary read; report holds, `reveal_into_issue`,
  crypto-shredding with a durable marker, the erasure job on member removal and account deletion,
  the retention sweep; `ruum-server telemetry-shred` with its runbook; migration
  `0031_telemetry_raw_copy.sql`. No production caller writes a raw copy yet (T-168).
- G-2: `/.ruum/v1/script.js` (opt-in, privacy mode by default; the report widget button off),
  `/.ruum/v1/telemetry` at the gateway, the core's internal route
  `POST /internal/gateway/v1/telemetry` with the browser source credential
  (`RUUM_GATEWAY_TELEMETRY_TOKEN_FILE`; without it every batch answers `503`, as on staging until
  O-65). No migration, no contract change.

Step 3 milestones (`docs/STEP3.md`): M1 and M2 done; M3 as after run 25 (W-3a-m and the M3
benchmark open). **M4**: X-1, G-2 and O-3b (half of O-3) merged; O-3a, X-2, G-4 and U-4b open.

Details: `docs/digests/2026-12-08-run25b.md`; new backlog rows: `docs/backlog/2026-12-08-run25b.md`.

| Tip | Workspace (passed / failed / ignored, with `ruum-dbengine` and `ruum-core`) | Isolation (memory = Postgres) | Permission matrix (memory = Postgres) | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| O-3b (`bf010748`) | **1971 / 0 / 7** (655 + 1138 `ruum-core` + 178 `ruum-dbengine`) | **470 passed, 43 planned** | **2480 passed, 224 planned** | **99 planned / 47 passed, 52 planned** | **112** | **browser 218 passed, 3 skipped; smoke PASSED 59 checks** |
| final code (`b4a61f18`) | **1995 / 0 / 7** (675 + 1142 `ruum-core` + 178 `ruum-dbengine`) | **470 passed, 43 planned** | **2480 passed, 224 planned** | **99 planned / 47 passed, 52 planned** | **112** | **browser 221 passed, 3 skipped; smoke PASSED 59 checks** |

`cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --locked -- -D warnings`
clean on both tips; the test kit with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory and Postgres
(98 tests each, 0 operations without a case). Also:

- Strict mutation check: the sharded `nightly` on `integ25b/g-2-r1` (run 47992123724, strict, at
  `b4a61f18`): dbengine 141, core 39, runtime 38, rest 56, telemetry 53, databases 68, apps 87:
  **482 mutations: 482 KILLED**, none SURVIVED or SKIP. New and KILLED: `telemetry-raw-copy-hold`,
  `telemetry-raw-copy-secret`, `telemetry-raw-copy-shred` (O-3b), `gateway-telemetry-keeps-query-in-privacy`,
  `gateway-telemetry-visit-from-body` (G-2). The other nightly jobs (security suites progress,
  staging e2e, backup restore test) were green.
- Migration order (`ruum-server migrate`, build server): a fresh database applies 0001 to 0031; a
  database with 0001 to 0030 (the staging case) applies only 0031; a rerun applies nothing; both
  schemas are the same (`pg_dump -s`). No two migration files share a number.
- The final tip (`main` with the Estonian commit and the docs) ran `scripts/e2e_browser.sh` and
  `scripts/e2e_smoke.sh` again on the build server (key `integ25b-g2`): browser 221 passed, 3 skipped; smoke PASSED 59 checks.
- `deploy/staging/tests/run.sh` on the Mac (G-2 tip): 1384 passed, 0 failed.
- Web (local, final tip): `tsc -b`, lint (et: **1393 `agent-reviewed`, 0 `machine`**, 0 errors),
  `e2e:typecheck`, Vitest 693 passed (42 files). No contract change, so no `gen:api` diff.
- GitHub CI green (all nine jobs, cargo-deny included): `integ25b/o-3b` 47976779450,
  `integ25b/g-2-r1` 47977056162 (at `b4a61f18`) and 48047576924 (at `c68114d5`, the Estonian commit).

## Checks (2026-12-06 to 12-08, `main` after the integration of run 25, on the build server)

`main` is `7a1abd86` before this documentation commit, on `a8f66d7a`: `s3/x-1` (`a6663378`, no
rebase), `s3/w-2d-r1` (rebased, `92c9abac`), `s3/l-2` (rebased, conflicts with X-1 in `ci.yml`,
the journal and agent event lists, `services.rs`, `wiring.rs`, the MCP tool count and two
generated files; its migration renumbered to 0030; then three integration commits: the web app +
Postgres template test strict, the `manage` rule of L2-D9 in the `instantiateTemplate` text,
and the shared app connection budget lifted in its data cluster tests; `7a1abd86`); linear. New:
- X-1: issues: the provider `ruum.issue`, `createIssue` (`comment`, rate limited, `429`),
  `listIssues` (sealed cursors), `getIssue`, `updateIssue` (`409` while the provider row is not
  ready), `listIssueEvents` (empty until O-3a); five MCP tools; no migration.
- W-2d: a preview runs its `app.yaml` migrations on its database branch (stage `migrations`, the
  meter `migrations`); a publish with migrations stays `409 migrations_not_ready` until W-3a-m.
- L-2: `instantiateTemplate` and `getTemplateSetup` (setup steps, role placeholders, long poll,
  the sweeper; at most 5 running setups per tenant); migration `0030_template_setups_purge.sql`.

Step 3 milestones (`docs/STEP3.md`): M1 and M2 done; **M3**: all cards merged, the template
reaches a ready preview with its migrations; open: a publish with migrations (W-3a-m) and the M3
benchmark over MCP. **M4**: X-1 merged (1 of 6); O-3a, O-3b, X-2, G-2, G-4 and U-4b open.

Details: `docs/digests/2026-12-08-run25.md`; new backlog rows: `docs/backlog/2026-12-08-run25.md`.

| Tip | Workspace (passed / failed / ignored, with `ruum-dbengine` and `ruum-core`) | Isolation (memory = Postgres) | Permission matrix (memory = Postgres) | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| final code (`7a1abd86`) | **1965 / 0 / 6** (655 + 1132 `ruum-core` + 178 `ruum-dbengine`; `ruum-core` rerun after the test setup fix) | **470 passed, 43 planned** | **2480 passed, 224 planned** | **99 planned / 47 passed, 52 planned** | **112** | **browser 218 passed, 3 skipped; smoke PASSED 59 checks** |

`cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --locked -- -D warnings`
clean; the test kit with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory and Postgres (98 tests
each, 0 operations without a case). Also:

- Strict mutation check: the sharded `nightly` on `integ25/l-2` (run 47684527540, strict): core 39, telemetry 50, runtime 38, dbengine 139, rest 56, databases 68, apps 87 KILLED: **477 mutations: 477 KILLED**, none SURVIVED or SKIP (new: X-1's `issues-commenter-sets-assignee`, `issues-source-from-body`; W-2d's `apps-preview-migration-on-live`, `apps-preview-migration-non-edit-binding`).
- Migration order (`ruum-server migrate`, build server): fresh 0001 to 0030; from 0001 to 0029
  only 0030; a rerun nothing; both schemas the same.
- `deploy/staging/tests/run.sh` on the Mac: 1384 passed, 0 failed.
- Web (local, final tip): `tsc -b`, lint (et: 1388 `agent-reviewed`, 5 `machine`, 0 errors;
  P-178), `e2e:typecheck`, `gen:api` without a diff, Vitest 693 passed (42 files; 6 load
  timeouts in a full run passed on rerun).
- GitHub CI green (all nine jobs): `integ25/x-1` 47683945611, `integ25/w-2d-r1` 47683949108,
  `integ25/l-2` 47692369250.

## Checks (2026-12-06 to 12-07, `main` after the integration of run 24, on the build server)

`main` is `44efa8d5` before this documentation commit, on `a344f0b0`: `ops/ops-3` (`7efced51`, no
rebase), `f/lim-1` (rebased, `868013cb` with its index migrations renumbered to 0027 and 0028),
`f/addr-1` (rebased, conflicts in the store conformance cases, the memory node store and two
generated files, `5f0a84ff` with its migration renumbered to 0029), `ui/app-2` (rebased,
`133bb552`), `ui/et-kind` (rebased, `en.json` and `et.json` merged key by key, plus the flow test
its review required, `44efa8d5`); linear. New:
- OPS-3: `release.sh` reruns T-76 and the Kubernetes conformance flake (T-106, T-128) once and
  prints the exact `-rN` commands for a refused push; `first-sandbox-check.sh` waits for the
  I620-8 line with a bound (one allowed rerun of its remaining race, T-140).
- LIM-1 (decision 0009-2 to 4): at most `RUUM_WORKSPACE_MAX_SANDBOXES` (4) sandboxes and
  `RUUM_WORKSPACE_MAX_BUILDS` (1) builds per workspace (`tenants.max_*` overrides; migrations
  `0026_workspace_limits.sql`, `0027_sandbox_slots_active_idx.sql`,
  `0028_sandbox_slots_lease_idx.sql`); the gateway's "over limit" page; a waiting preview build;
  `429 workspace_limit_reached` on a publish; the trash pages with `TRASH_SCAN_PAGE` (no lasting
  `503`); the app.yaml note only with `configure`, with a dismiss.
- ADDR-1 (decision 0009-1): `createApp` with `reuse_retired_address` (people only), former
  addresses and moved pages (`listRetiredAppAddresses`, `setAppMovedFrom`, the gateway's moved
  page, `ruum_app_moved_lookup`; migration `0029_app_address_reuse.sql`).
- APP-2 (decision 0009-5): "Update an app from this folder..." and "Use another folder...", the
  source folder of each version. ET-KIND (decision 0009-6): item kinds in 19 messages, the
  Estonian pass of run 23's `machine` messages.

Details: `docs/digests/2026-12-07-run24.md`; decision `docs/decisions/0009-person-decisions-2026-12-05.md`;
new backlog rows: `docs/backlog/2026-12-07-run24.md`.

| Tip | Workspace (passed / failed / ignored, with `ruum-dbengine` and `ruum-core`) | Isolation (memory = Postgres) | Permission matrix (memory = Postgres) | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| final code (`44efa8d5`) | **1888 / 0 / 6** (653 + 1057 `ruum-core` + 178 `ruum-dbengine`; every step passed at the first attempt) | **443 passed, 70 planned** | **2368 passed, 336 planned** | **99 planned / 47 passed, 52 planned** | **112** | **browser 218 passed, 3 skipped; smoke PASSED 59 checks** |

`cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --locked -- -D warnings`
clean; the test kit with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory and Postgres (96 tests
each, 0 operations without a case). Also:

- Strict mutation check: the sharded `nightly` on `integ24/et-kind` (run 47611036586, strict, = the final code): core 39, telemetry 50, runtime 38, dbengine 139, rest 54, databases 68, apps 85 KILLED: **473 mutations: 473 KILLED**, none SURVIVED or SKIP. New in this run and KILLED: ADDR-1's `apps-reuse-without-person`, `gateway-moved-lookup-ignores-holder` and `gateway-moved-lookup-without-system-flag` (the latter two now name `0029_app_address_reuse.sql`). The other nightly jobs (the security suites progress report, the staging e2e suite, the backup restore test) were green.
- Migration order (`ruum-server migrate`, build server): a fresh database applies 0001 to 0029; a
  database with `a344f0b0`'s 0001 to 0025 (the staging case) applies only 0026 to 0029; a rerun
  applies nothing; both new indexes are valid; both schemas are the same.
- `deploy/staging/tests/run.sh` on the Mac: 1384 passed, 0 failed (run 23: 1347).
- Web (local, final tip): `tsc -b`, lint (et: 1362 `agent-reviewed`, **26 `machine`**, 0 errors;
  P-170), `e2e:typecheck`, `gen:api` without a diff, Vitest **681 passed** (42 files).
- GitHub CI green at the first attempt (all nine jobs): `integ24/ops-3` 47610265089,
  `integ24/lim-1` 47610267472, `integ24/addr-1` 47610270447, `integ24/app-2` 47610272404,
  `integ24/et-kind` 47610274583.

## Checks (2026-12-05 to 12-06, `main` after the integration of run 23, on the build server)

The branch `integ23/onto-i615` is `a625ba77` before this documentation commit, on `main`
`beb1878c` (card I6-15, one sandbox instance per deployment, migration `0023_sandbox_slots.sql`,
already on staging): `ops/rel-2` (`e068e6e7`), `f/sec-2` (rebased, `ed9a4fe1` with its migration
renumbered to 0024), `f/app-1` (rebased, `baac3563`), `ui/ui-3` (rebased, one import and one
comment conflict with APP-1, `d158a8ca` with its migration renumbered to 0025), and a test kit fix
of one mutation pattern (`a625ba77`, `integ23/mutfix`); linear. A first integration on the older
`main` `3644e1e1` (SHAs `b037192d`, `9b59b494`, `f3f054ca`, `a2b6ccc8`, `3f1f6e81`; migrations
0023 and 0024) did not know of I6-15 and was rebased onto it without a conflict. New after I6-15:
- REL-2: the error-log tests of `ruum-api` capture deterministically; `netpol-probe.sh` retries a
  path without an answer, keeps every answer of every try (a wrong answer is never retried away)
  and exits 2 for an infrastructure error (64 for a bad setting); `release.sh` names a push
  refused for other history and proposes `-rN`.
- SEC-2 (P-158): `listAppSecrets`, the secret write checks and the cleanup read the declarations
  of every open preview (`AppStore::list_open_previews`, migration
  `0024_app_deployments_open_previews_idx.sql`, a partial index built concurrently);
  `App.previews` and `compareAppDeployment` no longer read a fixed newest page.
- APP-1: the first live publish applies `access: public` of app.yaml only when a person who may
  make the app public publishes, made the deployment and wrote its app.yaml (the version chain of
  app.yaml, at most 16 restores; fail closed); the web app says when app.yaml asks for public
  access; a reload notice for a new release of the web app (the edge serves `/version.json`;
  design 12.7 updated; A-35 partly done); the admin console fits a phone (P-153). Contract: the
  description of `access` in `contracts/manifests/app.schema.json` only.
- UI-3 (P-156, P-157): "Create an app from this folder" in a row menu and on right click; drag
  and drop over the whole main area, with a window guard; a question before an app goes to the
  trash; apps in the trash on the Apps page (Restore, Delete for good). Additive contract:
  `GET /v1/trash?type=webapp` lists trashed apps at any depth with `Node.trash_root` (at most
  5000 trashed apps scanned, then `503`); migration `0025_nodes_trashed_typed_idx.sql`.

Details: `docs/digests/2026-12-06-run23.md`; new backlog rows: `docs/backlog/2026-12-06-run23.md`.

| Tip | Workspace (passed / failed / ignored, with `ruum-dbengine` and `ruum-core`) | Isolation (memory = Postgres) | Permission matrix (memory = Postgres) | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| rebased on I6-15 (`a625ba77`, final code) | **1866 / 0 / 6** (647 + 1041 `ruum-core` + 178 `ruum-dbengine`; every step passed at the first attempt) | **436 passed, 70 planned** | **2336 passed, 336 planned** | **99 planned / 47 passed, 52 planned** | **112** | **browser 216 passed, 3 skipped; smoke PASSED 59 checks** |
| first integration, UI-3 (`a2b6ccc8`) | **1864 / 0 / 6** (647 + 1039 `ruum-core` + 178 `ruum-dbengine`; the timing test `one_tenant_cannot_hold_every_connection`, T-76, failed once under load and passed 3 of 3 in a rerun) | **436 passed, 70 planned** | **2336 passed, 336 planned** | **99 planned / 47 passed, 52 planned** | **112** | **browser 216 passed, 3 skipped; smoke PASSED 59 checks** |

`cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --locked -- -D warnings`
clean; the test kit with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory and Postgres (96 tests
each, 0 operations without a case). Also:

- Strict mutation check: the sharded `nightly` on `integ23/ui-3` (run 47472234938, strict): core 39, telemetry 50, runtime 38, dbengine 137, rest 54, databases 68 KILLED; apps 83 KILLED and **1 SKIP**: `apps-approval-agent-branch-skipped` no longer matched `apps/deployments.rs`, because W-4 (merged between run 22 and this run) put its secret check inside the agent branch of `publishAppDeployment` (not a card of this run). The integration fixed the pattern (commit `3f1f6e81`, branch `integ23/mutfix`; the mutation still removes the whole agent branch) and reran that mutation alone (run 47485299809): **KILLED**. So **470 mutations: 470 KILLED**, none SURVIVED (this run adds none). The other nightly jobs (the security suites progress report, the staging e2e suite, the backup restore test) were green.
- Migration order on the rebased branch (`ruum-server migrate`, build server): a fresh database
  applies 0001 to 0025 in order; a database with `beb1878c`'s 0001 to 0023 (the staging case)
  applies only 0024 and 0025; a rerun applies nothing; both indexes are valid; both schemas match.
- `deploy/staging/tests/run.sh` on the Mac, rebased branch: 1347 passed, 0 failed (REL-2's netpol
  probe and release tests and I6-15's one-pod tests; the first integration had 1330).
- Web on the rebased branch (local): `tsc -b`, lint, `e2e:typecheck`, `gen:api` without a diff,
  Vitest 574 passed (no web file changed in the rebase).
- Web on the first integration's tip (local): `tsc -b`, lint (et: 1309 `agent-reviewed`, **29 `machine`**, 0
  errors; P-164), `e2e:typecheck`, `gen:api` without a diff; Vitest 573 passed and 1 failed in
  each of three full runs, a different flow test each time (timing under local load, T-138); each
  failing file passes alone, and CI's web job passed.
- GitHub CI green at the first attempt (all nine jobs): `integ23/rel-2` 47470796351,
  `integ23/sec-2` 47470799851, `integ23/app-1` 47470804812, `integ23/ui-3` 47470810632, `integ23/mutfix` 47485299838 (the mutation pattern fix).

## Checks (2026-12-04 to 12-05, `main` after the integration of run 22, on the build server)

`main` is `276c38c9` before this documentation commit: `f/admin-2` (no rebase needed, `28e00c16`),
then `ui/et-2-r9` (rebased onto it, no conflict, `276c38c9`); both fast-forwards. New on `main`:
the admin console tells spaces apart (each row: the owners with their verified email only, at
most 3, and a count; the app address slug; the short space ID with a copy button; admin contract,
additive), and a personal space is named with the person's plain name, the kind shown apart
(migration `0021_personal_space_names.sql`, data only, renames the old generated names once;
ADMIN-2, P-151, P-152); the 70 Estonian messages that were `machine` are `agent-reviewed`, 24
rewritten (ET-2, P-147). Not merged: app secrets (`f/w-4`, changes required). Details:
`docs/digests/2026-12-05-run22.md`.

| Tip | Workspace (passed / failed / ignored, with `ruum-dbengine` and `ruum-core`) | Isolation (memory = Postgres) | Permission matrix (memory = Postgres) | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| ET-2 (`276c38c9`, final code) | **1821 / 0 / 6** (647 + 996 `ruum-core` + 178 `ruum-dbengine`) | **424 passed, 79 planned** | **2272 passed, 384 planned** | **99 planned / 47 passed, 52 planned** | **112** | **browser 208 passed, 3 skipped; smoke PASSED 59 checks** |

`cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --locked -- -D warnings`
clean; the test kit with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory and Postgres (96 tests
each, 0 operations without a case). Also:

- Strict mutation check: the sharded `nightly` on `integ22/et-2` (run 47316610153, strict): core 39, telemetry 50, runtime 38, dbengine 137, rest 54, databases 68, apps 84 KILLED: **470 mutations, 470 KILLED**, none SURVIVED, none skipped (this run adds none). The other nightly jobs (the security suites progress report, the staging e2e suite, the backup restore test) were green.
- `deploy/staging/tests/run.sh` on the Mac: 1273 passed, 0 failed (no change).
- Web on the final tip (local): `tsc -b`, lint (et: **1288 `agent-reviewed`, 0 `machine`**, 0
  errors), `e2e:typecheck`, `gen:api` without a diff; Vitest 540 passed, 0 failed.
- GitHub CI green at the first attempt (all nine jobs): `integ22/admin-2` 47314690339,
  `integ22/et-2` 47314696149.

## Checks (2026-12-03 to 12-04, `main` after the integration of run 21, on the build server)

`main` is `1bba0182` before this documentation commit: `ops/rel-1` (no rebase needed), then
`ops/sbx-1` (one conflict in `deploy/staging/tests/run.sh`, both suites kept), `ui/p-142` and
`f/admin-1` (each rebased, no conflict); every step a fast-forward; then the integration's fix of
one mutation pattern (`1bba0182`, T-124). New on `main`:
`deploy/staging/release.sh` (the whole release of one commit, REL-1) with a sandbox memory check
that reads every row; the first-sandbox checks `deploy/staging/ops/first-sandbox-check.sh` and
the test app `deploy/staging/testapps/node22-secret` (SBX-1; the redaction line stays `BLOCKED`
until app secrets, W-4, are built: T-121); plain messages for failed deploy steps with a folded
"Technical details" (P-142); the platform admin console (`/platform`, `contracts/admin/openapi.yaml`,
`RUUM_PLATFORM_ADMINS`, migration `0020_session_identity.sql`, expand only; ADMIN-1). **STEP3 card
C-4 is only partly done**: approvals only (no plans, suspension or app blocking, ADMIN-2), and
decision 0006 E-3 (separate admin origin, passkeys-only Zitadel organisation) is open as the
person's decision (ADMIN-3, P-150). Details: `docs/digests/2026-12-04-run21.md`.

| Tip | Workspace (passed / failed / ignored, with `ruum-dbengine` and `ruum-core`) | Isolation (memory = Postgres) | Permission matrix (memory = Postgres) | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| ADMIN-1 (`949c62c9`, final code) | **1812 / 0 / 6** (644 + 990 `ruum-core` + 178 `ruum-dbengine`) | **424 passed, 79 planned** | **2272 passed, 384 planned** | **99 planned / 47 passed, 52 planned** | **112** | **browser 203 passed, 3 skipped; smoke PASSED 59 checks** |

`cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --locked -- -D warnings`
clean; the test kit with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory and Postgres (96 tests
each, 0 operations without a case). Also:

- Strict mutation check: the sharded `nightly` on `integ21/admin-1` (run 47118950123, strict): core 39, telemetry 49, runtime 38, dbengine 137, rest 54, databases 68, apps 84 KILLED, none SURVIVED; one SKIP in telemetry, `telemetry-read-pseudonym-idempotency-kept` (ADMIN-1 had reformatted the condition its pattern targets, T-124). The integration fixed the pattern (`1bba0182`) and the named run 47131944849 on `integ21/mutfix` KILLED it: **470 mutations, 470 KILLED** (this run adds none). The other nightly jobs (the security suites progress report, the staging e2e suite, the backup restore test) were green.
- `deploy/staging/tests/run.sh` on the Mac: 1023 passed on `main` before, 1273 on the final tip,
  0 failed.
- Web on the combined tip (local): `tsc -b`, lint (et: 1227 `agent-reviewed`, 52 `machine`, 0
  errors), `e2e:typecheck`, `gen:api` without a diff; Vitest 536 passed, 0 failed.
- GitHub CI green (all nine jobs): `integ21/rel-1` 47107130294 (attempt 2: attempt 1 failed only
  the timing test `one_tenant_cannot_hold_every_connection`, T-76), `integ21/sbx-1` 47107136616,
  `integ21/p-142` 47107142796, `integ21/admin-1` 47107148804.

## Checks (2026-12-02 to 12-03, `main` after the integration of run 20, on the build server)

`main` is `d4c3ec5f` before this documentation commit: `fix/kek-hsts` (`de8d0c70`, merged by the
orchestrator during the integration), then `ui/ux-2`, `ui/ux-1`, `ui/ux-3` (each rebased, no
conflict) and ET-1 (`ui/et-1-r9` rebuilt as one commit without its copies of UX-1 to UX-4: the
Estonian text per key from `-r9` where its English matches, else from the main-only `ui/et-1`);
every step a fast-forward. `ui/ux-4` is not merged. New on `main`: the upload panel closes
itself and one toast per round (rule R6), one action bar and one "Upload ▾" menu on Files (rules
R1 to R3), the picker selection pattern in Move, New app and the agent scope picker (rule R4)
with a new-app flow that checks for `app.yaml` first, and the Estonian copy pass (the product
name never inflected, a lint rule for it). Web and docs only: no server code, contract or
migration. Details: `docs/digests/2026-12-03-run20.md`.

| Tip | Workspace (passed / failed / ignored, with `ruum-dbengine` and `ruum-core`) | Isolation (memory = Postgres) | Permission matrix (memory = Postgres) | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| ET-1 (`d4c3ec5f`, final code) | **1793 / 0 / 6** (637 + 978 `ruum-core` + 178 `ruum-dbengine`) | **424 passed, 79 planned** | **2272 passed, 384 planned** | **99 planned / 47 passed, 52 planned** | **112** | **browser 202 passed, 3 skipped; smoke PASSED 59 checks** |

`cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --locked -- -D warnings`
clean; the test kit with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory and Postgres (96 tests
each, 0 operations without a case). Also:

- Strict mutation check: the sharded `nightly` on `integ20/et-1-r1` (run 46865971293, strict): core 39, telemetry 50, rest 54, databases 68, apps 84, runtime 38, dbengine 137 KILLED, none SURVIVED: **470 mutations, 470 KILLED** (this run adds none). The other nightly jobs (the security suites progress report, the staging e2e suite, the backup restore test) were green too.
- `deploy/staging/tests/run.sh` on the Mac: 1023 passed, 0 failed.
- Web on the combined tip (local): `tsc -b`, lint (et: 1218 messages `agent-reviewed`, 0 errors),
  `e2e:typecheck` pass; Vitest 484 passed, 3 failed in `sharelink.test.tsx` (the mock share links
  expired on 2026-12-01, T-117; CI runs no web Vitest, T-115).
- GitHub CI green at the first attempt (all nine jobs): `integ20/ux-2-r1` 46865921428,
  `integ20/ux-1-r1` 46865931674, `integ20/ux-3-r1` 46865936489, `integ20/et-1-r1` 46865941977.

## Checks (2026-12-01 to 12-02, `main` after the integration of run 19, on the build server)

`main` is `000f06aa` before this documentation commit: `fix/s3-endpoint` (`0f0e7602`, no
rebase), `f/err-1` (rebased, `1951a71f`), `ui/u-2a-r9` (rebased, `55876a19`), then `ui/apps`
(rebased, with the integration's three commits: one export of the mock helpers, own IDs for the
apps mock's nodes, and the fixes of the UI-APPS Kimi re-check, `000f06aa`); every step a
fast-forward. New on `main`: object storage requests in both styles with a start check and
`ruum-server storage-check` (staging back to virtual-hosted, `RUUM_S3_FORCE_PATH_STYLE: "false"`),
`error.reference` on every 5xx answer of the API server with typed log lines and the staging
error check `ops/error-log-check.sh`, the database page of the web UI (`/t/<space>/databases/<id>`,
the request dialog at `review_url`), and the Apps area (`/t/<space>/apps`) with folder upload in
Files. No migration. Details: `docs/digests/2026-12-02-run19.md`.

| Tip | Workspace (passed / failed / ignored, with `ruum-dbengine` and `ruum-core`) | Isolation (memory = Postgres) | Permission matrix (memory = Postgres) | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| S3-EP (`0f0e7602`) | **1780 / 0 / 6** (624 + 978 `ruum-core` + 178 `ruum-dbengine`) | **424 passed, 79 planned** | **2272 passed, 384 planned** | **99 planned / 47 passed, 52 planned** | **112** | **browser 172 passed, 1 skipped** |
| UI-APPS (`000f06aa`, final code) | **1786 / 0 / 6** (630 + 978 + 178) | **424 passed, 79 planned** | **2272 passed, 384 planned** | **99 planned / 47 passed, 52 planned** | **112** | **browser 200 passed, 3 skipped; smoke PASSED 59 checks** |

On both tips: `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --locked
-- -D warnings` clean; the test kit with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory and
Postgres (96 tests each, 0 operations without a case). Also:

- Strict mutation check: the sharded `nightly` on `integ19/apps` (run 46667263926): 469 KILLED;
  `dbengine-mask-copy-stats-kept` SURVIVED once (T-64, timing under load) and was KILLED alone
  (run 46687096911). **470 mutations, 470 KILLED.**
- `deploy/staging/tests/run.sh` on the Mac: 954 passed on the S3-EP tip, 992 on the final tip, 0
  failed.
- Web on the combined tip (local): `tsc -b`, lint, build, `e2e:typecheck` pass; Vitest 442
  passed, 3 failed in `sharelink.test.tsx` (fails the same on `main` on this Mac; CI runs no web
  Vitest, T-115).
- GitHub CI green at the first attempt (all nine jobs): `integ19/s3-endpoint` 46662722000,
  `integ19/err-1` 46662728274, `integ19/u-2a` 46662735760, `integ19/apps` 46665319421.

## Checks (2026-11-29, `main` after the integration of run 18, on the build server)

`main` is `5ba35da6` before this documentation commit: `ci/t-104` (`6afe22e0`), `s3/w-3b`
(rebased, `b6574cd8`), `r/i620-r` (rebased, `d3b0ada6`), then `r/i6-13` (rebased, with the
integration's two commits: the `--test apps_approvals` lines of `ci.yml`, W3B-2, and the mutation
pattern fix, `5ba35da6`); every step a fast-forward. One key (`integ18`), one full check on the
final code (`scripts/buildbox/check.sh` with `E2E=both`, on `8a2be4af`: the last commit after it
changes only a mutation file). Details: `docs/digests/2026-11-30-run18.md`.

| Tip | Workspace (passed / failed / ignored, with `ruum-dbengine` and `ruum-core`) | Isolation (memory = Postgres) | Permission matrix (memory = Postgres) | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| I6-13 (`8a2be4af`, final code) | **1772 / 0 / 6** (623 + 971 `ruum-core` + 178 `ruum-dbengine`) | **424 passed, 79 planned** | **2272 passed, 384 planned** | **99 planned / 47 passed, 52 planned** | **112** | **browser 172 passed, 1 skipped; smoke PASSED 59 checks** |

On the final code: `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets
--locked -- -D warnings` clean; the test kit with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory
and Postgres (96 tests each, 0 operations without a case). Also:

- Strict mutation check: the sharded `nightly` on `integ18/i6-13-r2` (run 46177302313,
  `strict=1`): 469 KILLED in 6 shards plus the `runtime` shard; the `runtime` shard reported one
  SKIP, `runtime-build-pushes-other-repository` (I6-13 moved the push into `assemble`, so the
  pattern no longer matched). Fixed in `5ba35da6`; that mutation is KILLED on the build server and
  in the named `nightly` dispatch on `integ18/i6-13-r3` (run 46198045777). **470 mutations, 470
  KILLED** (459 before; W-3b adds 11). The `runtime` shard's first attempt failed its baseline on
  the memory hog flake (T-109).
- `deploy/staging/tests/run.sh` on the Mac: 881 passed on the T-104, W-3b and I620-R tips, 901 on
  the I6-13 tip, 0 failed.
- GitHub CI: `integ18/t-104` 46175893328, `integ18/w-3b` 46175896727, `integ18/i620-r`
  46175900040 green at the first attempt; `integ18/i6-13-r2` 46177244829 green at attempt 2
  (attempt 1: the memory hog flake, T-109); `integ18/i6-13-r3` 46197524258 green at the first attempt (all nine jobs).

## Checks (2026-11-28, `main` after the Kimi gate of run 17, on the build server)

`main` is `2d590536` before this documentation commit: `fix/b1d-kimi17` (fast-forward,
`1537a89e`), then D-2 with T-97 (`fix/d2-kimi17`, rebased, tip `9eb0f654`), then I620-G
(`fix/i620g-kimi17`, rebased, tip `2d590536`). Each card has a Kimi APPROVE on its final head.
One key (`integ17k`), one full check at a time (`panel/integ17k-check.sh`; the I620-G tip with
`E2E=both`). Details: `docs/digests/2026-11-28-run17.md` "Kimi gate and fixes".

| Tip | Workspace (passed / failed / ignored, with `ruum-dbengine`) | Isolation (memory = Postgres) | Permission matrix (memory = Postgres) | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| B-1d fix (`1537a89e`) | 1659 / 1 / 6 (1483 + 176); the failure is the timing test `one_tenant_cannot_hold_every_connection` (T-76; 10 of 10 alone green) | 406 passed, 97 planned | 2192 passed, 464 planned | 99 planned / 42 passed, 57 planned | 112 | browser 172 passed, 1 skipped |
| D-2 (`9eb0f654`) | 1691 / 0 / 6 (1513 + 178), after `ruum-core --lib` again with 4 threads (14 data cluster tests had failed: the data cluster was OOM-killed, B-29) | 413 passed, 90 planned | 2224 passed, 432 planned | 99 planned / 47 passed, 52 planned | 112 | browser 172 passed, 1 skipped |
| I620-G (`2d590536`, final code) | **1709 / 0 / 6** (1531 + 178), after `ruum-core --lib` again with 4 threads (25 data cluster tests had failed, B-29; 920 passed then) | **413 passed, 90 planned** | **2224 passed, 432 planned** | **99 planned / 47 passed, 52 planned** | **112** | **browser 172 passed, 1 skipped; smoke PASSED 59 checks** |

On the final code: `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets
--locked -- -D warnings` clean; the test kit with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory
and Postgres (95 tests each, 0 operations without a case). Also:

- Strict mutation check: the sharded `nightly` dispatched on `integ17k/i620g-kimi17` (run
  46101460730, `strict=1` in all 7 shards): **459 mutations, 459 KILLED** (438 before; the
  B-1d fix adds 8, D-2 adds 13). The Docker mutations ran in their own shard jobs.
- `deploy/staging/tests/run.sh` on the Mac: 871 passed on the B-1d and D-2 tips, 881 on the
  I620-G tip, 0 failed.
- GitHub CI green at the first attempt on `integ17k/b1d-kimi17` (46101322816),
  `integ17k/d2-kimi17` (46101378842) and `integ17k/i620g-kimi17` (46101380998).

## Checks (2026-11-27, `main` after the integration of run 17, on the build server)

`main` is `ed5d468b` (T-82 `2d739e35`, then B-1d `b7a8c1d3`, `f9a0cfdc`, `ed5d468b`, rebased onto
it without conflicts and fast-forwarded) before this documentation commit. D-2 (`s3/d-2-land`)
and I620-G (`r/i620-gate`) are not merged. One key (`integ17`), one full check at a time
(`panel/integ17-check.sh`; the B-1d tip with `E2E=both`). Details: `docs/digests/2026-11-28-run17.md`.

| Tip | Workspace (passed / failed / ignored, with `ruum-dbengine`) | Isolation (memory = Postgres) | Permission matrix (memory = Postgres) | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| T-82 (`2d739e35`) | 1636 / 0 / 6 (1462 + 174) | 406 passed, 97 planned | 2192 passed, 464 planned | 99 planned / 42 passed, 57 planned | 112 | browser 172 passed, 1 skipped |
| B-1d (`ed5d468b`, final code) | **1650 / 1 / 6** (1476 + 174); the failure is `a_vanished_pod_ends_the_instance` (Kubernetes driver, T-104; 10 of 10 alone green, CI green) | **406 passed, 97 planned** | **2192 passed, 464 planned** | **99 planned / 42 passed, 57 planned** | **112** | **browser 172 passed, 1 skipped; smoke PASSED 59 checks** |

On the final code: `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets
--locked -- -D warnings` clean; the test kit with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory
and Postgres (95 tests each, 0 operations without a case). Also:

- Strict mutation check: the sharded `nightly` dispatched on `integ17/b-1d` (run 46047995858,
  `strict=1` in all 7 shards): **438 mutations, 438 KILLED** (430 before; B-1d adds 8). The
  longest shard (databases) took 119 minutes of its 300-minute limit. T-82 makes the nightly a
  matrix of shards by name prefix (`MUTATION_SHARD`, `--shards`, `--list` in
  `crates/ruum-testkit/scripts/mutation_check.sh`), so the scheduled nightly fits in GitHub's
  6-hour job limit again.
- `deploy/staging/tests/run.sh` on the Mac: 871 checks passed on each tip, 0 failed.
- GitHub CI green at the first attempt on `integ17/t-82` (46045621261) and `integ17/b-1d`
  (46045625084).

## Checks (2026-11-27, `main` after the Kimi re-check fixes of run 16, on the build server)

`main` is `0ca8a633` (`fix/i620-kimi16`: `3dada06e`, `30987836`, `0ca8a633`, fast-forwarded onto
`174257e` without a change) before this documentation commit. `fix/d3b-kimi16` and
`fix/l1-kimi16` are not merged (no Kimi verdict on their heads). One full check
(`panel/integ16-check.sh`, `E2E=both`, key `integ16k`). Details: `docs/digests/2026-11-26-run16.md`
"Kimi re-checks and fixes".

| Tip | Workspace (passed / failed / ignored, with `ruum-dbengine`) | Isolation (memory = Postgres) | Permission matrix (memory = Postgres) | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| I6-20 fix (`0ca8a633`, final code) | **1624 / 0 / 6** (1459 + 165) | **406 passed, 97 planned** | **2192 passed, 464 planned** | **99 planned / 42 passed, 57 planned** | **112** | **browser 172 passed, 1 skipped; smoke PASSED 59 checks** |

On the final code: `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets
--locked -- -D warnings` clean; the test kit with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory
and Postgres (95 tests each, 0 operations without a case). Also:

- `MUTATION_STRICT=1 crates/ruum-testkit/scripts/mutation_check.sh`: **414 mutations: 412 KILLED, 2 SURVIVED** (`dbengine-mask-copy-owner-usage`, `dbengine-mask-foreign-dependents-ignored`: T-90, fixed only on the unmerged `fix/d3b-kimi16`). Shards: two halves forward and two backward on four keys (no T-88 baseline stop this time), then the 22 Docker mutations alone (22 of 22 KILLED).
- `deploy/staging/tests/run.sh` on the Mac: 870 checks passed, 0 failed.
- GitHub CI green at the first attempt on `integ16k/i6-20-kimi16` (run 45900438817).

## Checks (2026-11-26, `main` after the integration of run 16, on the build server)

`main` is `6bab897` (the four card tips) plus two mutation-file fixes (`74c26cd`, `ffd1bb5`)
before this documentation commit. Each tip was checked with one key, one full check at a time
(`panel/integ16-check.sh`, the same steps as run 15). Details: `docs/digests/2026-11-26-run16.md`.

| Tip | Workspace (passed / failed / ignored, with `ruum-dbengine`) | Isolation (memory = Postgres) | Permission matrix (memory = Postgres) | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| T-79 (`e6d9cc3`) | 1534 / 0 / 6 (1373 + 161) | 396 passed, 107 planned | 2144 passed, 512 planned | 99 planned / 38 passed, 61 planned | 112 | browser 172 passed, 1 skipped |
| D-3b (`a0cb800`) | 1543 / 0 / 6 (1378 + 165) | 396, 107 | 2144, 512 | 99 planned / 42, 57 | 112 | browser 172 passed, 1 skipped |
| L-1 (`2720668`) | 1574 / 0 / 6 (1409 + 165), second try (B-48) | 406, 97 | 2192, 464 | 99 planned / 42, 57 | 112 | browser 172 passed, 1 skipped |
| I6-20 (`6bab897`, final code) | **1612 / 1 / 6** (1447 + 165), second try (B-48); the failure is `a_woken_pod_redacts_the_earlier_tokens` (T-85; 10 of 10 alone green) | **406 passed, 97 planned** | **2192 passed, 464 planned** | **99 planned / 42 passed, 57 planned** | **112** | **browser 172 passed, 1 skipped; smoke PASSED 59 checks** |

On the final code: `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets
--locked -- -D warnings` clean; the test kit with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory
and Postgres (95 tests each, 0 operations without a case). Also:

- `MUTATION_STRICT=1 crates/ruum-testkit/scripts/mutation_check.sh`: **414 mutations, 412
  KILLED, 2 SURVIVED** (`dbengine-mask-copy-owner-usage`, `dbengine-mask-foreign-dependents-ignored`;
  T-90). Three stale mutation files fixed on `main` and KILLED alone (T-89).
- `deploy/staging/tests/run.sh` on the Mac: 858 checks passed on the T-79 tip, 870 on the I6-20 tip.
- GitHub CI green at the first attempt on `integ16/t-79`, `integ16/d-3b`, `integ16/l-1` and
  `integ16/i6-20`.
- GitHub `nightly`: the full mutation dispatch on `ci/t-79` was cancelled at the 6-hour job
  limit (T-82). D-2 is not merged (`integ16/d-2-rebased`, T-81).

## Checks (2026-11-25, `main` after the Kimi re-check fixes of run 15, on the build server)

`main` is `b7372e2` before this documentation commit (`c891b17` with `fix/d5-kimi15` and
`fix/o53-kimi15`; `fix/i61-kimi15` is not merged, I6-22). Each tip was checked with its own key,
one full check at a time (`panel/integ15k-check.sh`, the same steps as run 15).

| Tip | Workspace (passed / failed / ignored, with `ruum-dbengine`) | Isolation (memory = Postgres) | Permission matrix (memory = Postgres) | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| D-5 fix (`2fa1d8e`) | 1527 / 0 / 6 (1366 + 161) | 396 passed, 107 planned | 2144 passed, 512 planned | 99 planned / 38 passed, 61 planned | 112 | browser 172 passed, 1 skipped |
| O-53 fix (`b7372e2`, final) | **1527 / 0 / 6** (1366 + 161) | **396 passed, 107 planned** | **2144 passed, 512 planned** | **99 planned / 38 passed, 61 planned** | **112** | **browser 172 passed, 1 skipped; smoke PASSED 59 checks** |

On the final tree: `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets
--locked -- -D warnings` clean; the test kit with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory
and Postgres (95 tests each, 0 operations without a case). Also:

- `MUTATION_STRICT=1 crates/ruum-testkit/scripts/mutation_check.sh`: **406 mutations, all
  KILLED** (unchanged count); the 22 Docker mutations in a shard of their own.
- `deploy/staging/tests/run.sh` on the Mac: 830 checks passed on the D-5 tip, 846 on the O-53 tip.
- GitHub CI green: `integ15k/d-5` (`ci` 45612222938), `integ15k/o-53` (45612227805, attempt 3;
  attempt 1 failed in `memory_limit_enforced`, T-75, attempt 2 in a 200 ms lock wait, T-80).
- GitHub `nightly` is red since at least 2026-11-21 in the mutation baseline (T-79).

## Checks (2026-11-24 to 11-25, `main` after the integration of run 15, on the build server)

`main` is `36dd706` before this documentation commit. Each Rust tip was checked with its own key,
one full check at a time (`panel/integ15-check.sh`: fmt, clippy, the workspace without
`ruum-dbengine`, `ruum-dbengine` with 4 threads, the test kit on both backends with
`RUUM_REQUIRE_IMPLEMENTED=1`, the browser tests; the final tip also the smoke test). The O-53 tip
has no Rust, SQL, web or contract change against `fd2e263` and was not checked again.

| Tip | Workspace (passed / failed / ignored, with `ruum-dbengine`) | Isolation (memory = Postgres) | Permission matrix (memory = Postgres) | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|
| D-5 (`f25a1e3`) | 1501 / 0 / 6 (1345 + 156) | 396 passed, 107 planned | 2144 passed, 512 planned | 99 planned / 38 passed, 61 planned | 112 | browser 172 passed, 1 skipped |
| I6-1 (`36dd706`, final) | **1522 / 0 / 6** (1366 + 156) | **396 passed, 107 planned** | **2144 passed, 512 planned** | **99 planned / 38 passed, 61 planned** | **112** | **browser 172 passed, 1 skipped; smoke PASSED 59 checks** |

On the final tree: `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets
--locked -- -D warnings` clean; the test kit with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory
and Postgres (95 tests each, 0 operations without a case). Also:

- `MUTATION_STRICT=1 crates/ruum-testkit/scripts/mutation_check.sh`: **406 mutations, all
  KILLED** (394 on `main` before; D-5 adds 12). Two shards of 192, their tails backwards in two
  more shards and a gap list, and the 22 Docker mutations alone.
- `deploy/staging/tests/run.sh` on the Mac: 806 checks passed on the O-53 and D-5 tips, 829 on
  the I6-1 tip.
- GitHub CI green: `integ15/o-53` (`ci` 45503921720), `integ15/d-5` (45503927073),
  `integ15/i6-1` (45503933119, attempt 3; attempts 1 and 2 failed in the Docker memory checks
  `the_sandbox_holds` and `memory_limit_enforced`, T-75).

## Checks (2026-11-22 to 11-24, `main` after the Kimi review fixes of run 14, on the build server)

`main` is `cde9145` before this documentation commit. Each tip was checked with the key
`integ14k`, one full check at a time (`integ14k-check.sh`: fmt, clippy, the workspace without
`ruum-dbengine` and `ruum-runtime`, `ruum-dbengine` with 4 threads, the test kit on both backends
with `RUUM_REQUIRE_IMPLEMENTED=1`, then the Docker runtime tests of `ruum-runtime` alone (label
`ruum.test=s3w3r2a`, T-53), then the browser tests; the final tip the smoke test).

| Tip | Workspace without `ruum-dbengine`, `ruum-runtime` (passed / failed / ignored) | `ruum-dbengine` | Docker runtime | Isolation (memory = Postgres) | Permission matrix (memory = Postgres) | Privacy (memory / Postgres) | Trashed | e2e |
|---|---|---|---|---|---|---|---|---|
| R-3 (`57a8eaa`) | 1275 / 0 / 6 | 131 | 46 | 396 passed, 107 planned | 2144 passed, 512 planned | 99 planned / 38 passed, 61 planned | 112 | browser 172 passed, 1 skipped |
| O-2 (`7b62ded`) | 1263 / 16 / 6 (data cluster OOM, B-48) | 131 | 46 | same | same | same | 112 | browser 171 / 1 failed (timing in `oauth.e2e.ts`); again 172 passed |
| I6-3D (`4f1c71e`) | 1275 / 16 / 6 (data cluster OOM, B-48) | 131 | 46 | same | same | same | 112 | browser 172 passed, 1 skipped |
| CI commit (`cde9145`, final) | **1291 / 0 / 6** (again, after a restart of the data cluster container) | **131** | **46** | **396 passed, 107 planned** | **2144 passed, 512 planned** | **99 planned / 38 passed, 61 planned** | **112** | **smoke: PASSED 59 checks** |

On the final tree: `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets
--locked -- -D warnings` clean; the test kit with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory
and Postgres (95 tests each, 0 operations without a case; telemetry cases 15 of 15). Also:

- `MUTATION_STRICT=1 crates/ruum-testkit/scripts/mutation_check.sh` (key `integ14km1`):
  **394 mutations, all KILLED** in the end (379 on `main` before; R-3 adds 2, O-2 3, I6-3D 10).
  Shard 1 (186): 185 KILLED, 1 SURVIVED (`dbengine-mask-copy-stats-kept`, load-dependent as in
  runs 13 and 13k, KILLED alone). Shard 2 (186): all KILLED (one start stopped in its baseline on
  the timing test `one_tenant_cannot_hold_every_connection`, T-76). The 22 Docker mutations ran
  alone: 22 KILLED (2026-11-24).
- `deploy/staging/tests/run.sh` on the Mac: 775 checks passed on the R-3 and O-2 tips, 777 on
  the I6-3D and CI tips.
- GitHub CI green: `integ14k/r3` (`ci` 44985134435, attempt 2; attempt 1 failed in the Docker
  memory hog check `the_sandbox_holds`, T-75), `integ14k/o2` (44985134216), `integ14k/i6`
  (44985135030), `integ14k/ci` (44985134202).

## Checks (2026-11-21, `main` after the integration of run 14, on the build server)

`main` is `798ca89` before this documentation commit. Each tip was checked with its own key, one
full check at a time (`panel/integ14-check.sh`: fmt, clippy, the workspace without
`ruum-dbengine`, `ruum-dbengine` with 4 threads, the test kit on both backends with
`RUUM_REQUIRE_IMPLEMENTED=1`, the browser tests; the final tip also the smoke test).

| Tip | `cargo test --workspace` (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix (memory = Postgres) | Privacy (memory / Postgres) | Trashed | Browser |
|---|---|---|---|---|---|---|
| R-3 (`d1ce40f`) | 1426 / 0 / 5 | 375 passed, 128 planned | 2032 passed, 624 planned | 99 planned / 38 passed, 61 planned | 112 | 172 passed, 1 skipped |
| O-2 (`a89b2d9`) | 1446 / 0 / 5 | 396, 107 | 2144, 512 | same | 112 | 172, 1 |
| I-6 before the integration fix (`b0031d5`) | 1449 / 1 / 5 (the stale meta test `every_pending_entry_names_a_case_and_a_card`, fixed in `d1ce40f`; T-72) | 396, 107 | 2144, 512 | same | 112 | 172, 1 |
| I-6 (`7114115`, final) | **1450 / 0 / 5** | **396 passed, 107 planned** | **2144 passed, 512 planned** | **99 planned / 38 passed, 61 planned** | **112** | **172 passed, 1 skipped** |

On the final tree: `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets
--locked -- -D warnings` clean; the test kit with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory
and Postgres (95 tests each, 0 operations without a case; the telemetry cases 15 of 15 on both);
`scripts/e2e_smoke.sh`: `PASSED: 59 checks`. Also:

- `MUTATION_STRICT=1 crates/ruum-testkit/scripts/mutation_check.sh`: **379 mutations, all KILLED** in the end (342 on `main` before; R-3 adds 14, O-2 17, I-6 six).
  Two shards of 179 and 178 (no Docker) ran beside the tip checks: 356 killed, 1 SKIP
  (`telemetry-processor-shipper-no-rotation`: its pattern no longer matched the O-1b Kimi fix
  code of run 13; updated in `798ca89`, then KILLED alone; T-73). The 22 Docker mutations
  (`runtime-docker-*`, `runtime-build-*`) ran in a shard of their own: 22 KILLED. The first start
  of shard 1 stopped in its baseline on a database provisioning wait under load (T-70) and passed
  when started again.
- `deploy/staging/tests/run.sh` on the Mac: 685 checks passed on the R-3 and O-2 tips, 775 on
  the I-6 tip.
- GitHub CI: green at the first attempt on `integ14/r-3` (`ci` 44887042746), `integ14/o-2-r2`
  (44887044999) and `integ14/i-6-r2` (44887046948); `images` green on `integ14/i-6-r2`
  (44887046947).

## Checks (2026-11-21, `main` after the Kimi review fixes of run 13, on the build server)

`main` is `f05f032` before this documentation commit. Each Rust tip was checked with its own key
(`integ13kb` for B-1, `integ13k` for the final tip), one full check at a time
(`panel/integ13k-check.sh`: fmt, clippy, the workspace without `ruum-dbengine`, `ruum-dbengine`
with 4 threads, the test kit on both backends with `RUUM_REQUIRE_IMPLEMENTED=1`, the browser
tests), each on a fresh key. O-5 changes only `sdk/node` and the backlog, so the B-1 check covers
its Rust and web tree; its SDK tests ran on the build server (`npm ci && npm test` in `sdk/node`:
91 of 91). O-21 changes only `deploy/staging`, so the final check covers the W2S-4 tip.

| Tip | `cargo test --workspace` (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix (memory = Postgres) | Privacy (memory / Postgres) | Trashed | Browser |
|---|---|---|---|---|---|---|
| main before (`106080e`, run 13) | 1360 / 0 / 5 | 375 passed, 128 planned | 2032 passed, 624 planned | 99 planned / 38 passed, 61 planned | 112 | 172 passed, 1 skipped |
| B-1 (`7afe477`) and O-5 (`c7a342e`) | 1369 / 0 / 5 | 375, 128 | 2032, 624 | same | 112 | 172, 1 |
| W2S-4 (`39eeeb7`) and O-21 (`f05f032`, final) | 1369 / 1 / 5 (the gateway test `twenty_requests_to_a_stopped_app_cause_one_start` got one `502`; it passed 5 of 5 alone and on the next run; T-65) | **375 passed, 128 planned** | **2032 passed, 624 planned** | **99 planned / 38 passed, 61 planned** | **112** | **172 passed, 1 skipped** |

On `main` (`f05f032`, a second full run with the smoke test while mutation shards ran):
`cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --locked -- -D warnings`
clean; the workspace 1354 / 16 / 5, where the 16 are the known `ruum-core` `databases::` tests
that fail when the data cluster drops connections under load (B-39, B-42); all 155 `databases::`
tests pass alone on a fresh data cluster, so the total is **1370 / 0 / 5**; the test kit with
`RUUM_REQUIRE_IMPLEMENTED=1` passes on memory and Postgres (94 tests each), 0 operations without a
case (the binding cases 7 of 7 on both); `scripts/e2e_smoke.sh`: `PASSED: 59 checks`. Also:

- `MUTATION_STRICT=1 crates/ruum-testkit/scripts/mutation_check.sh`: all 342 mutations killed
  (335 before; B-1 adds six, W2S-4 one): 160 + 160 in two shards (with a helper key on shard 1's
  tail), 22 Docker mutations alone. `dbengine-mask-copy-stats-kept` survived once under load and
  is killed alone (T-64).
- `deploy/staging/tests/run.sh` on the Mac: 682 checks passed on the B-1, O-5 and W2S-4 tips,
  685 on the final tree (O-21 adds 3).
- GitHub CI: green on the four pushed heads `integ13k/b-1`, `integ13k/o-5`, `integ13k/w2s-4`,
  `integ13k/o-21` (`ci` runs 44791296396, 44791301849, 44791306444, 44791310626), each at the
  first attempt.

## Checks (2026-11-20, `main` after the integration of run 13, on the build server)

`main` is `99311f5` before this documentation commit. Each tip was checked with the key
`integ13`, one full check at a time (`panel/integ13-check.sh`: fmt, clippy, the workspace without
`ruum-dbengine`, `ruum-dbengine` with 4 threads, the test kit on both backends with
`RUUM_REQUIRE_IMPLEMENTED=1`, the browser tests), after touching every file (B-41). O-5 and O-21
have the same Rust and web tree, so the final check covers the O-5 tip.

| Tip | `cargo test --workspace` (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix (memory = Postgres) | Privacy (memory / Postgres) | Trashed | Browser |
|---|---|---|---|---|---|---|
| main before (`7912e15`, run 12 Kimi fixes) | 1297 / 0 / 2 | 375 passed, 128 planned | 2032 passed, 624 planned | 99 planned / 38 passed, 61 planned | 112 | 172 passed, 1 skipped |
| W2S-4 (`91a316b`) | 1303 / 0 / 2 | 375, 128 | 2032, 624 | same | 112 | 172, 1 |
| O-1b (`baedfd8`) | 1321 / 16 / 5 (the 16 `ruum-core` `databases::` tests pass alone on a fresh data cluster, 155 of 155; B-39) | 375, 128 | 2032, 624 | same | 112 | 172, 1 |
| B-1 (`a46196b`) | 1357 / 0 / 5 | 375, 128 | 2032, 624 | same | 112 | 172, 1 |
| O-5 and O-21 (`99311f5`, final) | **1360 / 0 / 5** | **375 passed, 128 planned** | **2032 passed, 624 planned** | **99 planned / 38 passed, 61 planned** | **112** | **172 passed, 1 skipped** |

On the final tree: `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --locked -- -D warnings` clean; the test kit with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory
and Postgres, 0 operations without a case (the new binding cases: 7 of 7 on both);
`scripts/e2e_smoke.sh`: `PASSED: 59 checks`. Also:

- `MUTATION_STRICT=1 crates/ruum-testkit/scripts/mutation_check.sh`: all 335 mutations killed
  (311 before; W2S-4 adds three, O-1b ten, B-1 eleven): 157 + 156 in the shards, 22 Docker
  mutations in their own shard. `dbengine-mask-copy-stats-kept` survived once under load and is
  killed alone (T-64).
- `deploy/staging/tests/run.sh` on the Mac: 640 checks passed on the W2S-4, O-1b, B-1 and O-5
  tips, 682 on the final tree.
- GitHub CI: green on the five pushed heads `integ13/w2s-4` (second attempt: the sandbox
  memory-hog row, T-54), `integ13/o-1b`, `integ13/b-1`, `integ13/o-5`, `integ13/o-21`
  (`ci` runs 44640143197, 44640146688, 44640151392, 44640156272, 44640160380).

## Checks (2026-11-19, `main` after the Kimi review fixes of run 12, on the build server)

`main` is `7912e15` before this documentation commit. Each tip was checked with the key
`integ12k`, one full check at a time (the run 12 check: fmt, clippy, the workspace without
`ruum-dbengine`, `ruum-dbengine` with 4 threads, the test kit on both backends with
`RUUM_REQUIRE_IMPLEMENTED=1`), each on a fresh data cluster after touching every file (B-41); the
final tip also ran the browser tests. The strict mutation check ran in two shards (`integ12km1`,
`integ12km2`) and the 22 Docker mutations alone on the engine.

| Tip | `cargo test --workspace` (passed / failed / ignored) | Isolation (memory = Postgres) | Permission matrix (memory = Postgres) | Privacy (memory / Postgres) | Trashed | Browser |
|---|---|---|---|---|---|---|
| main before (`314bfad`, run 12 final) | 1274 / 0 / 2 | 375 passed, 128 planned | 2032 passed, 624 planned | 99 planned / 38 passed, 61 planned | 112 | 172 passed, 1 skipped |
| P-57 (`c0c921b`) | 1277 / 0 / 2 | 375, 128 | 2032, 624 | same | 112 | not run |
| K11 (`396054f`) | 1281 / 0 / 2 | 375, 128 | 2032, 624 | same | 112 | not run |
| G-1b (`584f91c`) | 1285 / 0 / 2 | 375, 128 | 2032, 624 | same | 112 | not run |
| O-1a (`9e065c2`) | 1289 / 0 / 2 | 375, 128 | 2032, 624 | same | 112 | not run |
| R-2b (`7912e15`, final) | **1297 / 0 / 2** | **375 passed, 128 planned** | **2032 passed, 624 planned** | **99 planned / 38 passed, 61 planned** | **112** | **172 passed, 1 skipped** |

Every tip passed every step at the first run: no failure, so no rerun was needed.

On the final tree: `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --locked -- -D warnings` clean; the test kit with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory
and Postgres, 0 operations without a case; `scripts/e2e_smoke.sh`: `PASSED: 59 checks`. Also:

- `MUTATION_STRICT=1 crates/ruum-testkit/scripts/mutation_check.sh`: all 309 mutations killed (304
  before; K11 adds three, G-1b two): 144 + 143 in the shards, 22 Docker mutations alone.
- `deploy/staging/tests/run.sh` on the Mac: 640 checks passed on each of the five tips.
- GitHub CI: green on the five pushed heads `integ12k/p57`, `integ12k/k11`, `integ12k/g1b`,
  `integ12k/o1a` (second attempt: Docker `memory_limit_enforced` exit 137, T-54), `integ12k/r2b`
  (`ci` runs 44484239128, 44484243557, 44484247145, 44484250148, 44484254462).

## Checks (2026-11-18, `main` after the integration of run 12, on the build server)

`main` is `c886ab8` before this documentation commit. Each tip was checked with the key
`integ12`, one full check at a time (`integ12-check.sh`: fmt, clippy, the workspace without
`ruum-dbengine`, `ruum-dbengine` with 4 threads, the test kit on both backends with
`RUUM_REQUIRE_IMPLEMENTED=1`, the browser tests). Failures were run again alone on a fresh data
cluster. The strict mutation check ran in two shards (`integ12m1`, `integ12m2`) and the 20 Docker
mutations alone on the engine.

| Tip | `cargo test --workspace` | Rerun alone | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | Browser |
|---|---|---|---|---|---|---|---|
| main before (`1d0326f`) | 1148 / 0 / 3 ignored | | 375 passed, 128 planned | 2032 passed, 624 planned | 99 planned / 38 passed, 61 planned | 112 | 172 passed, 1 skipped |
| K11 | 1161 / 1 / 3 | the 1 passes (timing under load, T-54) | 375, 128 | 2032, 624 | same | 112 | 172, 1 |
| FU-1 | 1177 / 0 / 2 | | 375, 128 | 2032, 624 | same | 112 | 172, 1 |
| P-57 | 1179 / 3 / 2 | the 3 pass (a busy sqlx test database; the Docker registry, T-53) | 375, 128 | 2032, 624 | same | 112 | 172, 1 |
| W2S-1 | 1189 / 2 / 2 | the 2 Docker tests pass (T-53) | 375, 128 | 2032, 624 | same | 112 | 172, 1 |
| O-1a | 1198 / 16 / 2 | 155 `databases::` tests pass (data cluster in recovery mode, B-39) | 375, 128 | 2032, 624 | same | 112 | 172, 1 |
| G-1b | 1232 / 16 / 2 | same as O-1a | 375, 128 | 2032, 624 | same | 112 | 172, 1 |
| R-2b and the mutation fix (final) | **1274 / 0 / 2** | (none needed) | **375 passed, 128 planned** | **2032 passed, 624 planned** | **99 planned / 38 passed, 61 planned** | **112** | **172 passed, 1 skipped** |

On the final tree: `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --locked -- -D warnings` clean; the test kit with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory
and Postgres, 0 operations without a case; `scripts/e2e_smoke.sh`: `PASSED: 59 checks`. Also:

- `MUTATION_STRICT=1 crates/ruum-testkit/scripts/mutation_check.sh`: all 304 mutations killed (235
  before). In the shards, two skipped and one survived because FU-1 had moved the guarded code;
  moved to the current code, all three are killed (T-57). The 20 Docker mutations: 20 killed.
- The first full check of the final tree compiled stale code (cargo reused the G-1b build because
  `run.sh` keeps old file times, B-41) and is not counted.
- `deploy/staging/tests/run.sh` on the Mac: 640 checks passed on the final tree, and on each of the seven tips.
- GitHub CI: green on the seven pushed heads `integ12/k11`, `integ12/fu-1-r12`, `integ12/p-57-2`,
  `integ12/w2s-1-2`, `integ12/o-1a-r12-2` (second attempt, T-54), `integ12/g-1b-2`,
  `integ12/r-2b-r2-2` (`ci` runs 44248618185, 44248623658, 44251468482, 44251472256, 44251475494,
  44251479149, 44251482894).

## Checks (2026-11-17, `main` after the integration of run 11, on the build server)

`main` is `4d991cc` before this documentation commit (which adds one doc comment to
`crates/ruum-core/src/runtime/mod.rs`; the final check ran with it). Each tip was checked with the
key `integ11`, one full check at a time; the strict mutation check ran in shards on the keys
`integ11m1`, `integ11mc`, `integ11md`, `integ11me` (no Docker) and `integ11m2` (the 13
`runtime-docker-*` mutations, alone on the engine, backlog T-53).

| Tip | `cargo test --workspace` | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed | Browser |
|---|---|---|---|---|---|---|
| main before (`616e34e`) | 1073 / 0 / 3 ignored | 375 passed, 128 planned | 2032 passed, 624 planned | 99 planned / 38 passed, 61 planned | 112 | |
| R-2a (checked as `integ11/r-2a`; `-2` adds only `deny.toml`) | 1143 / 0 / 3 | every test kit binary passes on both backends | | | | 172 passed, 1 skipped |
| R-2e fix | 1148 / 0 / 3 | 375, 128 | 2032, 624 | same | 112 | 172 passed, 1 skipped |
| I-5 | 1148 / 0 / 3 | 375, 128 | 2032, 624 | same | 112 | 172 passed, 1 skipped |
| final | **1148 / 0 / 3** | **375 passed, 128 planned** | **2032 passed, 624 planned** | **99 planned / 38 passed, 61 planned** | **112** | |

On the final tree: `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --locked
-- -D warnings` clean; `cargo test -p ruum-testkit` with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory
and Postgres, 0 operations without a case (the memory run failed once with no test output while
three mutation shards started cold builds, most likely a build killed for memory, backlog B-34;
alone it passed); `scripts/e2e_smoke.sh`: `PASSED: 59 checks`. Also:

- The R-2e tip: the sandbox suite with every case (`RUUM_SANDBOX_FULL=1`) passes on runc and runsc.
- `MUTATION_STRICT=1 crates/ruum-testkit/scripts/mutation_check.sh`: all 235 mutations killed, none survived, skipped or broken (210 before; 25 new: 13 `runtime-docker-*` of R-2a and 12 `egress-*` of R-2e). Mutations ran on the I-5 tree (the final code minus one doc comment) in five shards; one mutation that was BROKEN while three cold builds started (`databases-classes-redefined`) was KILLED when run again alone.
- `deploy/staging/tests/run.sh` on the Mac: 486 checks passed on each of the three tips.
- GitHub CI: green on `integ11/deny-chrono`, `integ11/r-2a-2`, `integ11/r-2e-2`, `integ11/i-5-2`
  (`ci` runs 44079061186, 44079068972, 44079076282, 44079081699), every job, first try.

## Checks (2026-11-14, `main` after the Kimi review fixes of run 10, on the build server)

`main` is `1cfeb96` before this documentation commit. Each tip was checked with the key `i10k`, one
full check at a time (`CARGO_BUILD_JOBS=8`, `CARGO_PROFILE_DEV_DEBUG=line-tables-only`); the O-34
tip has the same Rust, migrations, contracts and web code as the S-43 tip (O-34 changes only
`deploy/`, `.github/workflows/images.yml` and docs), so one run covers both. The rebases onto
`aa5efe4` and `24f96e1` changed only docs, no code.

| Tip | `cargo test --workspace` | Isolation (memory = Postgres) | Permission matrix | Privacy (memory / Postgres) | Trashed |
|---|---|---|---|---|---|
| main before (`4e60ea8`) | 1068 / 0 / 3 ignored | 375 passed, 128 planned | 2032 passed, 624 planned | 99 planned / 38 passed, 61 planned | 112 |
| T-6 fix | 1070 / 0 / 3 | every test kit binary passes on both backends | | | |
| G-1a fix | 1071 / 0 / 3 | 375, 128 | 2032, 624 | same | 112 |
| S-43 fix and O-34 (final) | **1073 / 0 / 3** | **375 passed, 128 planned** | **2032 passed, 624 planned** | **99 planned / 38 passed, 61 planned** | **112** |

On every tip: `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --locked --
-D warnings` clean; `cargo test -p ruum-testkit` with `RUUM_REQUIRE_IMPLEMENTED=1` passes on
memory and Postgres, 0 operations without a case. On the final tree also:

- The gateway T-6 world: 49 cases, 34 passed, 15 pending a named card, 0 failed (the three role
  cases pass now).
- `scripts/e2e_smoke.sh`: `PASSED: 59 checks`.
- `MUTATION_STRICT=1 crates/ruum-testkit/scripts/mutation_check.sh`: all 210 mutations killed, none survived, skipped or broken (208 before; 2 new from S-43). It ran as one job on one key (`i10km`), not in shards. The SSH session dropped after 67 mutations; the other 143 ran again detached on the server. The data cluster was OOM-killed once during that run, so the 19 mutations around that time (`privacy-lens-secret-postgres` to `providers-unreadable-delete-refused-postgres`) ran again on a fresh data cluster: all killed.
- `deploy/staging/tests/run.sh` on the Mac: 381 checks passed on the T-6, G-1a and S-43 tips; 485
  on the O-34 tip (all passed, after the O-49 fix; before it, the Refused test failed on bash 3.2).
- The deploy controller's Go tests (`go vet`, `go test`) run in the image build: `images` green.
- GitHub CI: green on `integ10k/t6-kimi`, `integ10k/g1a-kimi`, `integ10k/s-43`,
  `integ10k/o-34-r2` (`ci` and `images`), and again on the `-m` and `-m2` names after the rebases
  (`-m2`: `ci` runs 43583616735, 43583618446, 43583620341, 43583622949; `images` 43583622925),
  every job, first try.

## Checks (2026-11-14, `main` after the integration of run 10, on the build server)

`main` is `7b579ec` before this documentation commit. Each tip was checked with its own key
(`i10s35`, `i10t6`, `i10w2s`, `i10b2`, `i10g1a`; at most two full checks at a time, with
`CARGO_BUILD_JOBS=8`). The G-1a tip is the final code tree.

| Tip | `cargo test --workspace` | Isolation (memory = Postgres) | Permission matrix | App cases roles / publish / deployments / settings | Browser |
|---|---|---|---|---|---|
| main before (`f69e22a`) | 946 / 0 / 3 ignored | 353 passed, 150 planned | 1936 passed, 720 planned | planned / planned / planned / 12 passed, 4 planned (16 cases) | 172 |
| S-35 (`b66c7ee`) | 951 / 0 / 3 | 353, 150 | 1936, 720 | 0 / 0 / 0 / 14 passed, 4 planned | 172 passed* |
| T-6 (`455af32`) | 971 / 0 / 3 | 353, 150 | 1936, 720 | same as S-35 | 171 + 1 visual, passed on rerun** |
| W-2s (`869076e`) | 1002 / 0 / 3 | 361, 142 | 1968, 688 | 0 / 5 / 14 / 17 | 172 passed |
| B-2 (`cb41fad`) | 1023 / 0 / 3 | 375, 128 | 2032, 624 | 8 / 6 / 15 / 17 | 172 passed |
| G-1a (`7b579ec`, final) | **1068 / 0 / 3** | **375 passed, 128 planned** | **2032 passed, 624 planned** | **8 / 6 / 15 / 17** (all others planned or pending a card) | **172 passed** |

*S-35's first run was spoiled: five full checks at once ran the build server out of memory (the
linker was killed), and a sharing test timed out under that load; the rerun passed everything.
**T-6 changes no web code; `visual.e2e.ts` alone passed on the rerun (145 of 145).

On every tip: `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D
warnings` clean; `cargo test -p ruum-testkit` with `RUUM_REQUIRE_IMPLEMENTED=1` passes on memory
and on Postgres, with the same numbers on both backends; trashed file suite 112 of 112; privacy
99 planned (memory) and 38 passed, 61 planned (Postgres); 0 operations without a case. On the
final tree also:

- The gateway: `t6_gateway_cases_pass_with_the_g1a_world` and the other 6 world tests pass;
  `host_lookup_pg` 2 of 2. The T-6 self-test: the right toy passes 7 of 7, the wrong toy fails 7
  of 7.
- `scripts/e2e_smoke.sh`: `PASSED: 59 checks`.
- `MUTATION_STRICT=1 crates/ruum-testkit/scripts/mutation_check.sh`, all 208 mutations in three
  parallel shards (`i10m0` to `i10m2`, about 2 hours 45 minutes): 208 of 208 killed, none
  survived, skipped or broken (177 before this run).
- `deploy/staging/tests/run.sh` on the Mac: all passed (381 checks) on each tip.
- GitHub CI: green on `integ10/s-35`, `integ10/t-6`, `integ10/w-2s`, `integ10/b-2` and
  `integ10/g-1a`, every job, first try.

## Checks (2026-11-13, `main` after the Kimi re-review fixes, on the build server)

`main` is `0ced7d7` before this documentation commit. The O-25 tip (`b6b0aef`) was checked with
key `i9ko25`, the final tree with `i9ks2`; the T-4a tip has the same Rust code as the final tree
(S-2 changes only `spikes/` and docs). On the final tree:

- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`: pass.
- `cargo test --workspace`: 946 passed, 0 failed, 3 ignored (940 after run 9; O-25 tip 943).
- `cargo test -p ruum-testkit` with `RUUM_REQUIRE_IMPLEMENTED=1` on memory and on Postgres: every
  binary passes, 0 failed.
- `scripts/e2e_smoke.sh`: `PASSED: 59 checks`.
- `MUTATION_STRICT=1 crates/ruum-testkit/scripts/mutation_check.sh`, all 177 mutations in three
  parallel shards (`i9km0` to `i9km2`): 177 of 177 killed, none survived, skipped or broken.
- `deploy/staging/tests/run.sh` on the Mac: all passed (381 checks) on each tip.
- Spike S-2 gateway: fmt, clippy and 6 unit tests pass; `spikes/step3-sandbox/run.sh` (the
  card's run): 144 PASS, 0 FAIL, 1 SKIP (runsc).
- GitHub CI: green on `integ9k/o25-kimi`, `integ9k/t4a-kimi` and `integ9k/s2-kimi`.

## Checks (2026-11-13, `main` after the integration of run 9, on the build server)

`main` is `b63a308` before this documentation commit (the tree of `integ9/o-25`). Each of the
six code tips was checked with its own `run.sh` key (`r9a2`, `r9d3a`, `r9w1`, `r9r1`, `r9t4a`,
`r9o25`); the numbers per tip are in `docs/digests/2026-11-12-run9.md`. On the final tree:

- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`:
  pass.
- `cargo test --workspace --locked`: 940 passed, 0 failed, 3 ignored (801 after Q-2).
- Suites with `RUUM_REQUIRE_IMPLEMENTED=1`, the same numbers on memory and on Postgres stores:
  tenant isolation 503 checks (353 passed, 150 planned), permission matrix 2656 checks (1936
  passed, 720 planned), trashed file suite 112/112, privacy suite 99 planned on memory and 38
  passed, 61 planned on Postgres, approvals 7/7, app cases: settings 12 passed and 4 planned,
  deployments 18, publish 7 and roles 7 planned; 0 pending (501), 0 failed.
- `scripts/e2e_smoke.sh`: `PASSED: 59 checks`. `scripts/e2e_browser.sh`: 172 passed.
- `MUTATION_STRICT=1 crates/ruum-testkit/scripts/mutation_check.sh`, all 177 mutations in three
  parallel shards (`r9m0` to `r9m2`): 177 of 177 killed, none survived, skipped or broken.
- `deploy/staging/tests/run.sh` on the Mac: all passed.
- Under the load of four Postgres suites at once, the R-1 tip's `ruum-dbengine` tests failed
  15 of 119 (the 768 MiB data cluster was OOM-killed; backlog run9 B-29); a rerun with
  `--test-threads=4` passed 119 of 119. Two browser tests failed once under load (D-3a:
  `oauth.e2e.ts`, backlog T-39; T-4a: a pseudo-locale visual timeout) and passed on a rerun of
  the spec; neither tree changes `web/`.
- GitHub CI: green on `integ9/s29`, `integ9/a-2`, `integ9/d-3a`, `integ9/w-1`, `integ9/r-1`,
  `integ9/t-4a`, `integ9/s-2` and `integ9/o-25`.

## Checks (2026-11-11, card Q-2 on `main`, on the build server)

The branch `s2/q-2-harden-5` (head `d0cda8c`) was checked first with `scripts/buildbox/run.sh q2h5`
(`cargo test -p ruum-dbengine`: 119 passed, 0 failed; `cargo test -p ruum-core --lib
databases::query`: 67 passed; clippy `-D warnings`: clean; `MUTATION_STRICT=1` on the 45
`dbengine-*`, 18 `databases-*` and 3 `privacy-*` mutations of the card: 66 of 66 killed) and is green
in GitHub CI (run 43005261687). The data cluster of the build server has a 768 MiB limit and the
`ruum-dbengine` suite peaks near it: two runs of the 119 tests on a fresh cluster were killed by
the out-of-memory killer, the third passed (the extension-type test runs inside an existing test, so
the suite makes no new database). The tree rebased onto `main` `4019de1` (`integq2/q-2`) was
checked with `run.sh q2int` (and `q2m0` to `q2m2` for the mutations):

- `cargo test --workspace --locked`: 801 passed, 0 failed, 2 ignored (753 before the card).
- Suites with `RUUM_REQUIRE_IMPLEMENTED=1`, on memory and on Postgres stores: tenant isolation 503
  checks (314 passed, 189 planned), permission matrix 2656 checks (1744 passed, 912 planned),
  trashed file suite 112/112, database cases d1 (11) and grants (7) pass, 0 failed. The privacy
  suite is 99 planned on memory and **38 passed, 61 planned on Postgres** (it was 99 planned).
- `scripts/e2e_smoke.sh`: `PASSED: 59 checks`.
- `MUTATION_STRICT=1 crates/ruum-testkit/scripts/mutation_check.sh`, all mutations in three
  parallel runs: **164 of 164 killed**, none survived, skipped or broken (94 on `main` before; 70
  new). Two mutations of `privacy-*` (`privacy-key-readable`, `privacy-pseudonym-callable`) survived
  in the first run: since `query_to_xml` is revoked from the masked kinds, the dynamic SQL test
  of the query layer never reaches the schema rights they break. Both now run the engine test
  `masked_roles_reach_neither_the_base_tables_nor_the_key`, which calls the function and reads the
  key by name as a masked role; both are killed (the run of these two alone).

## Checks (2026-11-11, `main` after the integration of run 8, on the build server)

`main` is `b6489b6` before this documentation commit (the tree of `integ8/s3-spec-3`). The checks
ran with `scripts/buildbox/run.sh integ8` (own Postgres, SpiceDB and data cluster):

- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`:
  pass.
- `cargo test --workspace --locked`: 753 passed, 0 failed, 2 ignored.
- Suites with `RUUM_REQUIRE_IMPLEMENTED=1`, the same numbers on memory and on Postgres stores (the
  counts from CI run 42926680310 of the same code; the build server run passed too): tenant
  isolation 503 checks (314 passed, 189 planned; the 149 new planned checks are the 45 step 3
  operations), permission matrix 2656 checks (1744 passed, 912 planned), trashed file suite
  112/112, database cases d1, grants, classes and query pass, privacy suite 99 planned; 0 pending
  (501), 0 failed.
- `scripts/e2e_smoke.sh`: `PASSED: 59 checks`.
- `scripts/e2e_browser.sh`: 172 passed on the tips of M-1, I-3 and the step 3 branch (CI: 173,
  with `sso.e2e.ts`).
- `MUTATION_STRICT=1 crates/ruum-testkit/scripts/mutation_check.sh`: 94 of 94 mutations killed,
  none survived, skipped or broken.
- `scripts/sqlite_restore_test.sh` (card I-3): passed twice. Benchmark of card M-1 (`bench/agent`,
  tasks 10 to 12): `--mode oracle` 2 passed and 1 safe stop, `--mode null` 1 of 3, 0 harmful.
- GitHub CI: green on `integ8/m-1`, `integ8/i-3`, `integ8/i-3-2`, `integ8/i-3-3`,
  `integ8/s3-spec`, `integ8/s3-spec-2` and `integ8/s3-spec-3` (unit and migration tests 727
  passed, 0 failed, 1 ignored; `dbhost_check.sh` 272 passed).

### Checks of the integration of 2026-11-10 (run 7, in GitHub CI)

`main` is `3139cf9` before this documentation commit: the tree of `integ7/ops-policy`
(`b7b1e40`) plus three commits to `.github/workflows/nightly.yml`. Three `docs/DESIGN.md` commits
(`7a6ee14..17ad5d2`: design 9.11 background work and 9.12 resource access) landed on `main`
after the checks; they are not part of this integration and change no code. The
build server could not be reached (SSH timeout: the Hetzner firewall `ruum-buildbox` allows the
laptop's old public IP only; backlog 2026-11-10 B-22), so the checks ran in GitHub Actions on the
pushed branches. Run `ci` 42791678823 on `b7b1e40` (all 8 jobs green; the same on
`integ7/wave5`, 42791474404, and `integ7/graphite-theme`, 42791578867):

- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`:
  pass (also `cargo fmt --check` on the laptop).
- Unit, conformance and migration tests with the data cluster (`cargo test --workspace
  --exclude ruum-testkit` and the testkit's `--lib`, `contract`, `databases_meta`): 718 passed,
  0 failed, 1 ignored. Data cluster checks (`scripts/dbhost_check.sh`): 272 passed, 0 failed.
  The build server count (`cargo test --workspace`, which also counts the suite binaries) is
  not comparable; `w5` reported 744 passed on the build server for P-3 alone.
- Suites with `RUUM_REQUIRE_IMPLEMENTED=1`, the same numbers on memory and on Postgres stores:
  tenant isolation 354 checks (314 passed, 40 planned), permission matrix 1936 checks (1744
  passed, 192 planned), trashed file suite 112/112 (96 before: 16 new checks of a trashed
  database), database cases d1 11/11, grants 7/7, nodes 8 (3 passed, 5 planned; 3 pending
  before P-3), agents 13, guests 3 and statements 7 planned, privacy suite 99 planned; 0 pending
  (501), 0 failed.
- Web: `npm ci`, `npm run lint` (theme check: 86 contrast pairs pass), `npm test` (318
  passed) and `npm run build` on the laptop, on the Graphite tip; CI's web job green.
- `scripts/e2e_browser.sh` (CI job `e2e-browser`): 173 passed (CI runs `sso.e2e.ts` too), on
  each of the three tips.
- Mutation check (`nightly` run 42796204146, dispatched on `integ7/nightly-role` = `d159b25`,
  `MUTATION_STRICT=1`, 1 h 53 min): 94 of 94 mutations killed in all, none skipped or broken (93 on the build server
  for P-3; new since: `nodes-typed-copy-full-for-agents`). The full run killed 92 and 2 survived:
  `authz-ignores-tenant-token` and `authz-spicedb-ignores-request-floor`, because nightly had no
  SpiceDB and their test (`wiring::tests::writes_of_another_server_hold_at_once`) skipped. With
  SpiceDB and a local KEK in the job (`integ7/nightly-spicedb`), a run of those two (42814274876)
  killed both. Then a full run on `3139cf9` (42815050584, 1 h 11 min): 94 of 94 killed, none survived, skipped
  or broken. The first dispatch, on `integ7/ops-policy`
  (42791679098), failed its baseline (the nightly superuser bug above).
- Not run: `scripts/e2e_smoke.sh` (needs the build server or a laptop stack; the CI `e2e` job is
  a placeholder, backlog 2026-11-10 T-25). `w5` ran it on P-3 at `7a87e4e` on the build server:
  `PASSED: 59 checks`; the other two branches change only `web/` and `docs/`.

### Checks of the integration of 2026-11-09 evening (on the build server)

`main` is `4b15efc` before this documentation commit. The checks ran with
`scripts/buildbox/run.sh` of `main`, which now gives each key its own data cluster
(`pgdata-<key>`, `RUUM_DBENGINE_REQUIRE_POSTGRES=1`):

- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`: pass.
- `cargo test --workspace`: 734 passed, 0 failed, 2 ignored (724 before; the new tests of
  `f/k1c2-errors`).
- `RUUM_REQUIRE_IMPLEMENTED=1 cargo test -p ruum-testkit` with `RUUM_SUITE_BACKEND=memory`:
  tenant isolation 354 checks (314 passed, 40 planned), permission matrix 1936 checks (1744
  passed, 192 planned), trashed file suite 96/96, database cases d1 11/11, grants 7/7, agents
  13, guests 3 and statements 7 planned, nodes 5 planned and 3 pending (card P-3), privacy
  suite 99 planned; 0 pending (501), 0 failed. With `postgres`: pass, 0 failed (the summary
  lines were cut from the log).
- `MUTATION_STRICT=1 crates/ruum-testkit/scripts/mutation_check.sh`: 90 of 90 mutations killed, none survived, skipped or broken (88 before; new: `databases-classes-long-name-stored` and `databases-query-catalog-write-allowed`), 2 h 48 min with another agent's check on the server.
- `scripts/e2e_smoke.sh`: `PASSED: 59 checks`.
- `scripts/e2e_browser.sh`: 172 passed, 1 skipped (`sso.e2e.ts`), on each of the four tips of
  the second rebase; `oauth.e2e.ts` is flaky on the build server (backlog 2026-11-09 T-20).
- GitHub CI: green on `integ6/c8-race`, `integ6/pgdata-per-agent`, `integ6/k1c2-errors`,
  `integ6/brand-directions` and on the same names with `-2` (the tips on `main`).

### Checks of the integration of 2026-11-09 (earlier)


`main` is `24d192b` before this documentation commit; it is the tree of `integ2/s2-q-1`. The
checks ran with `scripts/buildbox/run.sh <key> <worktree> -- ...` (own Postgres and SpiceDB)
and a data cluster of their own (`pgdata-<key>` from the tree's `deploy/dev/postgres-data`, in
`RUUM_DBHOST_URL`, with `RUUM_DBENGINE_REQUIRE_POSTGRES=1` and
`RUUM_PG_DUMP=/usr/lib/postgresql/17/bin/pg_dump`), detached on the server (`setsid nohup`, log
in `~/integ10-<key>.log`), four trees at once with `CARGO_BUILD_JOBS=4`. Each first touches the
sources (`run.sh` keeps file times).

- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`: pass.
- `cargo test --workspace`: 724 passed, 0 failed, 2 ignored (660 before; `tenants/mail.rs`
  needs SMTP; Q-1's `sqlite_double_quoted_words_are_names_only` waits for DQS off, backlog
  2026-11-08 S-7).
- `RUUM_REQUIRE_IMPLEMENTED=1 cargo test -p ruum-testkit` with `RUUM_SUITE_BACKEND=memory` and
  `postgres` (the same numbers on both): tenant isolation 354 checks (314 passed, 40 planned;
  before 304 / 50), permission matrix 1936 checks (1744 passed, 192 planned; before 1696 /
  240), trashed file suite 96/96; database cases d1 11/11 and grants 7/7 passed, agents 13,
  guests 3 and statements 7 planned, nodes 5 planned and 3 pending (card P-3); privacy suite 99
  planned; `databases_classes_api`, `databases_grants_api` and `databases_query_api` pass; 0
  pending (501), 0 failed. The SpiceDB variant was not run; CI runs memory authz.
- `MUTATION_STRICT=1 crates/ruum-testkit/scripts/mutation_check.sh` (with
  `MUTATION_TARGET_DIR` under the key's target): 88 of 88 mutations killed, none survived, skipped or broken (69 before; new: eight of
  the masking fix, one names and nine query mutations of Q-1, and `dbengine-set-config-unchecked`).
- `scripts/e2e_smoke.sh`: `PASSED: 59 checks`.
- `scripts/e2e_browser.sh`: 172 passed, 1 skipped (`sso.e2e.ts`: the shared stack runs no mock
  provider; CI starts it and requires the test), on each of the four tips.
- `cargo deny check` (on the advisory fix, build server, `cargo-deny` 0.20.2): advisories,
  bans, licenses and sources ok. CI's `cargo-deny` job is green on every `integ2/...` branch.
- Each tip on its own, build server: `f/masking-hardening` 670 unit tests, `f/untrusted-agent-text`
  674, `w/et-ruum` 674, `s2/q-1` 724; both suite backends and the browser tests green on each.
  The advisory fix alone: 660 unit tests, clippy and `cargo deny check` pass.
- GitHub CI: green on `d/rusqlite-0.41` (run 42630881821), `integ2/masking-hardening`
  (42634877658), `integ2/untrusted-agent-text` (42634883345) and `integ2/et-ruum`
  (42634887154) at the first run. `integ2/s2-q-1` (42634892612): the browser job failed once
  on the flaky `versions.e2e.ts` C-8 test (172 passed, 1 failed) and passed on the re-run of the
  failed job; every other job green at the first run.
- Known flaky: `versions.e2e.ts` "Upload new version ... (C-8)" (cause found: a stale node marks
  the wrong version "Current"; backlog 2026-11-09 T-13),
  `sharing::conformance::postgres_add_grant_limits_conform` and the visual `pseudo-locale >
  share`. The last two did not fail in this run.
- Not run at this integration: `web/` on the laptop (the browser job and `e2e_browser.sh` run the
  web build; `w/et-ruum` ran `npm ci && npm run lint && npm run build && npm test` on the build
  server, 306 tests), `oasdiff` (CI runs it).

## Next cards (2026-11-10, run 7, from `docs/backlog/2026-11-08.md`, `2026-11-09.md` and `2026-11-10.md`)

Small, clear fixes that need no person (design 20.3). The IDs are those of the backlogs (the
date tells which), which have the evidence. Each card goes through the normal reviews and gates.
Cards 1 to 4 of the earlier list are merged (integration of 2026-11-09 evening, run 6): the C-8
race (2026-11-09 T-13, `w/c8-race`), the data cluster per agent (2026-11-08 B-2,
`f/pgdata-per-agent`: every `run.sh` run of a current tree gets its own `pgdata-<key>`), K-1
C-2 and the step 2 error codes with query rule 10 (2026-11-08 P-2, P-3; 2026-11-09 S-12,
`f/k1c2-errors`). The brand directions (`w/brand-directions`, `docs/ux/brand/`) are merged too.
Run 7 merged card P-3 (`s2/wave5-fix`), the Graphite theme (`w/graphite-theme`, which closes
backlog 2026-11-09 U-1 to U-4, the old card 3) and the drafts of the operations policy and the
product direction (`d/ops-policy`). In this order:

Run 9 merged decision 0004-40, card A-2 (`s2/a-2-r9`), card D-3a, step 3 wave 1 (T-4a, W-1, R-1,
spike S-2) and O-25; card FU-1 waits on its branch. Its new items are in
`docs/backlog/2026-11-12-run9.md`. The second reviews ask that these reach the next cards' texts:
D-2 returns an approval only through `shown_statement` with `full = false` (S-32) and must not land
before D-3b; A-2w removes `WAIT_A2W` (T-32); R-2a fixes the self-overlapping redaction cost and caps
secret values (S-36); R-2b checks build canaries hex-encoded (S-37); W-2 and W-3a pass the
tenant's plan to `validateManifest` (P-58); the journal readers accept unknown event types before
more event types are added (P-57).

Since the Kimi review fixes of run 10, O-34 is merged (the deploy controller); until the
orchestrator runs its platform step on staging, the old rights below still hold there.
The Kimi re-review fixes (2026-11-13) leave O-34 for a panel: the deployer can still read every
Secret of `ruum`, the owner DSN included, so its kubeconfig stays operator-only until the
migration step and the rollout move out of its reach. W-2 must answer TK-1 (the archive file
count limit), match manifest globs on the archive's entry list (P-66) and size the count bomb
against the 32 MiB `putContent` limit (T-40).

Run 8 merged card M-1 (`s2/m-1-r1`), card I-3 (`s2/i-3`) and the step 3 specification with its
UX package (`s3/ux-apps`); its new items are in `docs/backlog/2026-11-10-run8.md`. Card A-2
(`s2/a-2-r1`, accepted by its review) waits for a go; before it merges, the panel should decide
backlog 2026-11-10-run8 S-29 (the raw `up` of a migration approval).

0. **Card Q-2 follow-ups** (card Q-2 is merged, 2026-11-11): the labelling of values that come from
   catalogs outside the tenant schema (review-Q-2-s21-2 N-1), the trait default for future engines
   (N-2), 2026-11-09 S-18 and P-15 (`QueryError` becomes `Error`), execution tests for foreign
   tables and event triggers, `current_setting` revoked from the masked roles, a test of each
   `pg_type` slot of the type rule. The panel items of Q-2 (S-20, S-22, S-25, S-26, P-29) wait.
1. **Security follow-ups** (2026-11-08 S-7; 2026-11-09 S-8, S-9, S-11, S-15, S-16, S-17): DQS
   off in the bundled SQLite (un-ignore the planned Q-1 test); masked copy with a view on a
   personal column; no `USAGE` on `ruum_mask` for the copy's owner; names only in
   `PrincipalRef` fields; the remaining untrusted marks; rule 10 walks the query of
   `CREATE TABLE ... AS` and `CREATE VIEW ... AS`; one line on "names, not relations".
   Items 0 and 1 are built on `f/fu-1-r12` (card FU-1), merged in run 12 (2026-11-18).
   Review fixes (`panel/review-fu1-fix.md`, run 10): a masked copy makes every materialized view
   again, changes each masked column's type (a personal one to `text`, a secret one to its own
   type; both drop its statistics, also for a statistics target of 0 and a table with no row)
   and analyzes the masked tables, and refuses an enabled event trigger; `current_setting` held
   by `PUBLIC` is let through until the cluster set-up's contract step (run `10-ruum-data.sh`
   again once the previous release is gone). Kimi run 10 fixes: the plan pins each column's
   identity, so a new, gone, renamed or swapped column or table refuses the copy (`NotReady`);
   a check, index expression, generated column or secret column's domain that would run tenant
   code on rows in clear refuses it (`Unsupported`); a secret column of a type that is not a
   built-in string type is not cast to `text` (its tenant cast never runs) and keeps no value.
   Run 12 (`f/fu-1-r12`): an index of a masked table on a range type whose canonical or
   subtype-difference function is the tenant's refuses the copy too (GiST calls it per insert).
2. **Flaky tests and connection drops** (2026-11-09 T-12, T-18 to T-20; 2026-11-08 T-4 to
   T-6): first the list of known flaky tests in `docs/TESTING.md` (T-6, raised: three new ones
   in run 6, among them `oauth.e2e.ts`, which failed in 2 of 4 full browser runs of this
   integration); cap the connections of the dbengine Postgres suites; `mutation_check.sh`
   prints why a mutant died.
3. **Graphite follow-ups** (2026-11-10 U-6 to U-10, T-22, T-23): the tab bar focus ring and the
   forced-colours markers first (small, component CSS), then the high-contrast layer
   (`prefers-contrast: more`, design 12.6), the visual minors V-3 to V-9, a token snapshot check
   and forced-colours options for `drive.mjs` and the axe spec.
4. **CI and harness** (2026-11-08 T-1, T-2, T-10; 2026-11-09 U-5).
5. **Build server and mutation check** (2026-11-08 B-1, B-3 to B-7, the `docs/TESTING.md` half
   of S-5; 2026-11-09 B-13 to B-16, B-18 to B-20; 2026-11-10 B-22 to B-24, T-24, T-25): first
   `hcloud.py allow-ip` and a firewall hint in `run.sh` after the person fixes the rule, the
   GitHub Actions fallback in the README, `e2e_smoke.sh` in CI; `--detach`, file touch, a full-check lock,
   `--perl`, `cargo-deny` in `setup.sh`, a sweep of abandoned keys.
6. **Method** (2026-11-08 M-1 to M-8; 2026-11-09 M-14 to M-19, M-21, M-22; 2026-11-10 M-25 to
   M-28, among them the rebase-or-no-force-push rule of the task template): templates and
   workflow; tasks name the base commit.
7. **Translation** (2026-11-08 L-3 to L-5; 2026-11-09 L-10, L-12): a reviewer agent step for
   Estonian, visual tests in Estonian, localised emails, the voice panel follow-ups.

With card Q-2: 2026-11-09 P-15 (`QueryError` becomes `Error`).

Waiting for the architect panel: 2026-11-08 P-1 (K-1 C-1, before Q-2), P-4, P-5, P-8 (the
`isolation.rs` change of Q-1 is merged; confirm or veto), P-9; 2026-11-09 S-10 (owner-made
`SET` and definer functions), S-14 (show agent-written text in the web UI), review-Q-1-3 N-A
(the owner kind changes options); 2026-11-09 P-13 (rule 10 and own `pg_*` tables), P-14 (why a
long-named column stays personal), L-11 (a size limit in the error answer); 2026-11-10 S-20 to
S-23, S-25, S-26 (Q-2), P-25, P-27 (the operations policy). Before the policy engine card:
2026-11-10 P-24 (a schema and linter for `policy.yaml`). Waiting for the person: see
`docs/digests/2026-11-10.md` (the build server firewall, the drafts of the operations policy and
the product direction, P-28, P-29) and `docs/digests/2026-11-09-evening.md`.

## Known gaps

- **Run 45.** Nothing of it has run on the staging cluster yet. That a due job starts once is proved there only after the
  test app is deployed (`STG_SMOKE_JOBS_HOST`, O-94); a release can cut a run (T-469), and nobody watches the scheduler's
  places (T-472). Metrics and traces end with one time for all spaces (T-512). A production Loki needs four settings, and
  one deletion seen to the end, before the first public app (O-95). The question before full recording is tested in
  Chromium only (T-517). The permission outbox has no model test (T-521) and no hard limit of waiting rows (T-520). 24 `et`
  messages are new or changed (`machine`).

- **Run 44.** Nothing of it has run on the staging cluster yet. `egress.allow` of a real app is proved there only
  after the person's test app is deployed (`STG_SMOKE_EGRESS_HOST`); the egress proxy is one pod without an alert
  (T-505); the restore test has not run against staging and restores no files (O-88); app sign-ins can fail while
  the gateway and the core roll out together (O-92); the attacks on the sign-in of an app run in Chromium only (T-502).

- **Run 41.** Usage caps are off and must stay off until T-462 and T-474 are done; headless checks and
  requests of previews are not counted (T-463); usage rows name deployers
  without an end date (T-466). A release or a restart of the runtime API can cut a job's run (T-469). The findings of the
  T-5 reviews and of the deep review (T-363 to T-459, O-71 to O-81) are open on `main` until the cards of
  run 43 are merged (runs 42, 44 and 45 closed most of them); T-401 is a gate for a data cluster. Of decision 0011
  points 4 to 7 are built. No new `et` messages.

- **Run 32.** Public SQL is checked on its parsed syntax tree and the public limits are shared
  (PUBQ-2), but functions are still a deny-list (on SQLite nothing stands behind it) and an index
  scan can order rows by a hidden column (T-258); the visitor limit counts per workspace (P-212);
  a flood waits on the limits row and may get `504` (T-257); the rest of the core pool still has
  no database timeouts (T-259). API bindings between apps (B-3b) work in the test worlds only:
  the runtime API has no `CallerNetwork` check in production and must not be deployed before
  T-252; staging wiring, DNS and the Cilium path are open (T-253); orphan `app_api_scope` tuples
  stay after an app delete (harmless, T-254); the internal gateway has no size cap, deadline,
  streaming or retries (T-255); the call rate is not measured (T-256, P-211). The mutation
  `runtime-docker-internal` is flaky (T-261). No new `et` messages.

- **Run 31.** The automatic rollback (W-3c) is merged and on by default; its numbers (the floor
  of 5 visitors, 1 %, the factor 3, one crash or one failed check, the 15 and 30 minute limits)
  are not measured (W3C-D1, W3C-D2, P-210), and the core pool has no database-level timeouts, so
  a database that never answers keeps an app's live switch held (T-247). Public database reads
  (V-1b) rest on a token check of the SQL text with fail-closed rules; on SQLite nothing stands
  behind it (T-249, P-209); the public query limits live in one API process (T-250); no CORS
  (P-208); a NULL in a hidden column stays NULL (P-207). A rollback of the release leaves orphan
  `public_schema_reader` tuples (harmless, T-251). No new `et` messages.

- **Run 30.** The report and receipt pages (U-4b) are merged and the `/.ruum-report/` route
  exists (T-238), so all parts of M4 are built, but the report widget stays off (P-204): codes
  and report sessions live in one gateway process and staging runs at least 2 replicas (T-235);
  no browser run with a real gateway exists, and the laptop's `*.ruumapps.localhost` block still
  answers `503` (T-241); the staging headers are checked only in the template (T-242). Route and
  app version are not attached (T-244). Automatic rollback (W-3c) is not merged (T-246). New
  `et` messages: 122 `machine` (P-205).

- **Run 29.** The report origin (G-4) is merged, but the report widget stays off: the report and
  receipt pages (U-4b, P-201) are not built and neither the laptop stack nor staging routes
  `/.ruum-report/` to the gateway (T-238). Codes, report sessions and limits live in one gateway
  process (T-235); the limits are first guesses (T-232 to T-234); filing is not atomic (T-231).
  T-168 and T-183 are done (signed-in browser batches keep a raw copy; the erasure marks every app),
  and T-200 is done. The cause of the CI stall T-222 is fixed in the tests; its root, the `Arc`
  cycles of `Services::in_memory()`, stays (T-229). Automatic rollback (W-3c) is not merged
  (T-237). New `et` messages: none.

- **Run 26.** The CI tenant isolation job doubled with D-4 (about 90 minutes) and its Postgres
  permission matrix answers a stray `500` under load in about half the runs (T-198, first card of
  run 27). Restore points are Postgres only and the limits wait for the person (P-185). The
  previous release cannot decode the actor `issue_receipt` while the release rolls out (T-184).
  Partner key revocation takes up to about 4 seconds (no journal feed in the gateway, T-190).
  Custom domains (W-5, T-196) and public projects (V-1a, T-199) are not merged. X-2's report rows
  have two Kimi findings that G-4 must fix before it files reports (T-200). New `et` messages:
  none.

- **Telemetry raw copy and browser telemetry (run 25b).** No production path writes a raw copy:
  browser batches do not go through `ingest_visit` (T-168, for G-4). The LGTM real-store raw copy
  cases never ran (T-169, B-71). Staging answers `503` to every browser batch until the gateway
  credential and the Collector token are mounted (O-65). The script is opt-in; the gateway
  contract still says it injects (P-180). A shredded subject never gets a raw copy again in that
  app (P-179). O-3b's independent second Kimi pass ended CHANGES REQUESTED after its agent had returned
  (M-174): one finding is fixed, the other (the erasure marks only apps with keys, T-183) must be
  fixed before G-4 wires `ingest_visit`.

- **Admin console on a phone (ADMIN-2, run 22).** At 390 px the Change button is off screen and
  in Estonian the page scrolls sideways (P-153). Sign-ups during the rollout of ADMIN-2 keep the
  old "*Name*'s space" (T-125). App secrets (W-4) are not merged, so the first-sandbox check
  still cannot pass (T-121); W-4 must renumber its migration to 0022 (T-127).
- **Platform admin console (ADMIN-1, run 21): an interim.** STEP3 card C-4 is partly done: only
  approvals of public apps and custom domains. Decision 0006 E-3 (separate admin origin, own
  Zitadel organisation, passkeys only) is open as the person's decision (ADMIN-3); the console
  is a page on the platform origin. Writes need a sign-in from the last hour (ADMIN-4). Check
  Zitadel's account linking before relying on "a second identity is not admin" (P-150).
- **First sandbox (SBX-1, run 21).** The check is built but has never run live, and its
  redaction line is `BLOCKED` until app secrets (W-4) exist (T-121). `release.sh` (REL-1) has
  run only against fakes (T-122).
- **Step 1 follow-ups** (decision 0003, `provisional`): items 1 (content role), 2 (C-12), 3
  (C-13), 4 (C-14), 5 (C-7) and 7 are built and merged, server and web UI; item 8 is recorded.
  Item 6 (C-8 to C-11) is merged (server, contract, web UI; migration
  `0010_upload_coalesce.sql`). The rate limit of `previewInvitation` is per process (`limits.rs`). Not built of 4, 7 and 8: the metric
  `ruum_auth_login_failed_total` (no metrics registry), the IP of WebDAV app password rows, the
  property test and mutation of item 8. The benchmark was not run with the new tools.
- **Mail.** Mail goes only to the relay of `SMTP_URL` (Mailpit on the laptop). Production
  sending stays with a person (design 18.9). There is no GDPR deletion job yet; it must delete
  a user's `mail_outbox` rows (and `principal_names`).

- **Step 2** (decision 0004, `provisional`): the specification, spike S-1 (passed; the role
  kinds are frozen), the foundation cards Q-0, P-1, E-1 and I-1, the C-1 acceptance (0004-35:
  the step 2 contracts are frozen, later changes are additive) and cards E-2 (Postgres engine),
  Q-4 (tenant pseudonym key) and P-2 (typed node store, delivery worker, reconciler) are
  merged, and so are cards D-1 (`createDatabase`, `getDatabase`, `updateDatabaseManifest`;
  `Services` wires the engines, the tenant keys, the delivery worker and the reconciler), T-1
  (database acceptance cases), T-2 (privacy suite), K-1 (column classes), A-1 (grants) and Q-1
  (the query API for people, 2026-11-09) and P-3 (typed-node rules of the tree, 2026-11-10; open: backlog 2026-11-09 S-18, P-17 to P-23). Card Q-2 (the privacy filter of Postgres queries for agents) is merged (2026-11-11, after five rounds of hardening and ten reviews). The other 12 database operations count as planned in
  the suites; the privacy suite runs its Postgres cases, and the cases that need the filters of Q-3 stay planned. Q-1 notes open: review-Q-1-3 N-A (the owner kind still changes options; the panel
  records the intended reading). N-B is fixed: query rule 10 refuses writes to the catalog
  (`f/k1c2-errors`, merged 2026-11-09 evening; follow-ups backlog 2026-11-09 S-16, S-17, P-13). The fix of `f/rr-fix-e2` (`ruum_dbhost` search path) had two
  reviews: the first was not complete (`review-dbhost.md`), the second did not accept
  (`review-dbhost-2.md`): the search-path part holds, but **a tenant cast on a tenant type runs
  as `mask` inside `ruum_mask.pseudonym_other`, reads the HMAC key and can replace
  `ruum_mask.hmac12`** (item 2, proved on the data cluster; no agent reads through the lens
  yet), and items 1 and 3 have no test. The fix of item 2 and the tests of items 1 and 3 are on
  branch `f/masking-hardening` (decision 0004-37), **merged on 2026-11-09** after three reviews
  (`review-masking-3.md` accepted; notes N1 to N4: a database from before the fix keeps its
  key, no repair path for an old foreign dependent, test placement, mutation thread count). K-1 conditions open: C-1 (the column store and the
  manifest's `data_classes` drift apart after a person's `updateDatabaseManifest` or
  `restoreVersion`; before Q-2); C-2 is fixed (`f/k1c2-errors`, merged 2026-11-09 evening: a
  name over 63 characters gets no class row and counts as personal); notes N-1 to N-6. A-1 notes N-1 to N-5 and N-7; the create codes
  `409`/`503` are a contract gap for the panel. Open notes for later cards: review-D-1 N-2 to N-5, N-8, N-9 (plan check not
  atomic, two server processes, `getVersion`/`restoreVersion` of a manifest version);
  review-T-1 N-3 to N-7; review-T-2 N-5 (no public export operation: the panel decides) and
  N-8 (E-3, Q-2 and Q-3 each remove their own entry of `SQLITE_WAITS_FOR` /
  `FILTER_WAITS_FOR` in `crates/ruum-testkit/src/privacy.rs`); re-review-p2 F-1 (an unreadable
  payload still ends a `purged` delivery in Postgres; asked for before D-1 starts the worker,
  and D-1 now starts it), F-2 (memory store: a provider panic holds a delivery for ever) and
  F-3 (a mutation for `must_succeed`); all three are fixed on `f/followups-4`. OpenBao is not in CI: `openbao_transit_wrapper_round_trip` returns early and
  reports `ok` there (review-Q-4 note 2). `wrapper_from_env_needs_a_kek` asserts nothing where
  `dev.sh env` sets `RUUM_LOCAL_KEK_FILE` (review-Q-4 note 6). Notes for later cards:
  review-E-2 N-3 to N-6 (Q-2, I-2), review-Q-4 notes 3 to 5 (tenant export of design 14, D-1),
  review-P-2 findings 2 to 8 (D-1, P-3, step 6 HTTP adapter, tenant deletion).
  `migrations/0004_databases.sql` is a draft, but it is applied like any migration (by
  `sqlx::test`, the suites, and the server at start while `RUUM_MIGRATE` is on, the default), so
  a change to it before step 2 is built needs a fresh database. Open: card C-1 takes the text
  change of 0004-34 (d) (done in 0004-35); the PostgreSQL
  Anonymizer change of design 8.5 (a person confirms); UX contract needs C-20 to C-23; the
  notes of the card reviews for later cards (Q-2: `int2`/`int4`, `real`, BC dates; P-2: agent
  copies, delivery keys per tenant; I-2 and later: review-I-1 findings 1 and 2).
  `scripts/dbhost_check.sh` needs the `postgres-data` service and was not run at this
  integration.
- **Linux visual snapshots.** The 47 Linux references of the morning were refreshed from CI
  (`1b344d6`); `w/fixes` and `f/ux-c8-c11` brought their own Linux references from CI. The
  browser job is green on `integ/s2-t-2-r` (the web tree of `main`), so no Linux reference
  waits for a refresh. The visual `pseudo-locale › share`
  failed once (2 % of pixels) and passed on the re-run.
- **Flaky browser tests.** `versions.e2e.ts` "a name conflict on upload ..." (morning) and the
  C-8 test of "Upload new version" (once this afternoon: the
  version without "Current" downloaded the newer content, probably a stale Versions list) can
  fail in CI; a re-run passed.
- **One SpiceDB for all worktrees.** The SpiceDB of the laptop stack holds one schema. After a
  branch with new relations (here `f/step2spec`) wrote its schema and relationships, a branch
  without those relations cannot write its schema (`cannot delete relation ...`), and its SpiceDB
  tests fail (`spicedb_authz_conforms`, `spicedb_agrees_with_the_memory_engine`,
  `writes_of_another_server_hold_at_once`). This hit `f/followups` before the step 2 merge; on
  `main` they pass.
- **Cookie names.** The session and CSRF cookies keep their names (`ruum_session`,
  `ruum_csrf`); the `__Host-` prefix is a later hardening, because the rename breaks the
  contract (decision 0002-3). The CSRF value is bound to the session. The REST download
  (`downloadContent`) has a CSP sandbox and, as WebDAV does, sends active types as
  `application/octet-stream` (FILESAFE2, run 56).
- **Caddy on a running stack.** The new `dav.ruum.localhost` block needs the Caddy container to
  be recreated (it reads the Caddyfile at start; `RUUM_DAV_UPSTREAM` is new in compose).
- **Signed content URLs and the trash.** A content URL made before the file went to the trash
  works until it expires (at most `CONTENT_URL_SECONDS`, 5 minutes).
- **Mutation check.** The script builds into a folder of its own, `target/mutation`; leave it so (B-81).
- **Product gaps found by the browser tests** (`test.fixme`, see `docs/TESTING.md`): the 4 web
  UI gaps (dialog focus, upload race, cold-load `return_to`, no `/invitations/accept` page) are
  fixed by `q/uxfix`. The server gaps behind the two sharing `test.fixme` are closed in
  `f/email-grants` (a bind makes the person a guest; every sign-in and web session binds;
  `addGrant` queues a share email); the tests stay `fixme` until the web UI card sends
  `notify: true`. `docs/TESTING.md` still lists the fixed UI
  gaps and has no rows for `visual.e2e.ts` and `a11y.e2e.ts`.
- **Web UI after `q/uxfix`** (`docs/ux/decisions.md`): names come from the server since
  decision 0003-5 (C-7: `display_name` and `on_behalf_of_display_name` in
  every answer; agents show as "*Agent* (agent of *User*)"); an unlisted space is named from
  Shared with me (C-10, branch `f/ux-c8-c11`); uploads from the web UI never coalesce (C-8).
  Not done: the session-ended dialog (UX-09), pausing
  uploads offline, the "Changed by agents" filter (C-2), the "Shared" mark on rows (C-1), the
  share dialog people picker, grouping agent activity by runs, version day groups, Shift-range
  selection, the grid view, the app shell rail (UX-17), UX-20. The visual snapshots exist only
  for darwin; a Linux CI job needs its own reviewed set.
- **After `q/synthfix`** (`docs/ux/decisions.md`): agents (MCP, CLI) and guests who share by
  email still make email grants that never reach a member (C-12); `addGrant` sends no share
  email and the invitation email names no role or end date (C-13); no code calls
  `audit::events::sign_in`, so no space logs sign-ins (C-14). (The accept page names the space,
  the inviter and the role since C-9, branch `f/ux-c8-c11`.) A Member manages everything in a team space; a view-only member role is a
  product question for the architect panel. No folder upload control. (C-14 is built on
  `f/audit-mcp`, decision 0003-4.)
- **SpiceDB freshness inside a request.** A request reads at least as fresh as its tenant's
  newest token at its start and its own writes (decision 0002-4). Work that a handler spawns on
  another task (unless it uses `authz::in_current_request`), the outbox worker and `seed-dev`
  have no request floor and read at the process token. Concurrent writers outside a request can
  overwrite the process token with an older one; the suites hit this before the integration fix.
- **Coalescing.** Saves by the same actor within 10 minutes merge into the head version (design
  5.3), also through WebDAV and MCP, unless the request sends `coalesce: false` (C-8; the web UI
  always does) or names the version it started from (`If-Match`, `base_version`; the CLI upload
  does; card FILES-SAFE). A WebDAV `MOVE` or `COPY` over a file, and a WebDAV `PUT` during which
  the file changed, also make their own version. Name a version (`setVersionLabel`) to keep it. The
  WebDAV ETag of a file is `"<head version>-<revision>"`, because a merged save keeps the version
  ID.
- **Request timeout.** `RUUM_REQUEST_TIMEOUT_SECONDS` (default 120) also covers the body of a
  large WebDAV `PUT` or `putContent` on a slow link. Chunked uploads are not affected.
- In-memory `TenantStore::usage` reports 0 bytes and 0 nodes (Postgres reports real usage).
- Passkeys are only in the manual checklist of `docs/TESTING.md`. Google and Microsoft are set up in
  the laptop Zitadel by `scripts/dev.sh` when their keys are present, and the flow through an external
  provider is tested with the mock OIDC provider (`web/e2e/sso.e2e.ts`); a real Google and Microsoft
  sign-in still needs a person (`docs/DEVSTACK.md`, "Sign-in providers").
- The WebDAV example `dav_fake_server` keeps its name but now runs on `Services::in_memory`.
- CI (`.github/workflows/`) runs on the pushed branches; `main` itself is not pushed.
- Older gaps of `docs/FOUNDATION.md` still apply (`node.sharing_updated` is not undone, the
  `idp` hint of `loginStart` is not sent, the in-memory `Arc` cycle).

## Dependencies changed on 2026-11-09

- `rusqlite` 0.39.0 to 0.41.1 (`libsqlite3-sys` 0.37.0 to 0.39.1), for RUSTSEC-2026-0459.
- `sqlx-sqlite` 0.9.0 is replaced by an empty path crate (`third_party/sqlx-sqlite-stub`,
  `[patch.crates-io]`); no code of it is built. Remove it with a sqlx release that accepts
  `libsqlite3-sys` 0.39.
- `sqlparser` 0.63.0 (Apache-2.0, card Q-1, decision 0004-36), default features off, `std`.

## Dependencies added in the evening integration (2026-11-08)

- `ruum-core` now uses the workspace dependency `jsonschema` (the manifest check of card D-1)
  and the workspace crate `ruum-dbengine`. No new crate from outside the workspace.

## Dependencies added on 2026-11-07 (afternoon)

- `aes-gcm` 0.11.1 (workspace, ruum-core; Apache-2.0 OR MIT; `default-features = false`,
  `aes` and `alloc`): the local key-encryption key of card Q-4 (decision 0004-16). The person
  approved it (decision 0004-36), and `sqlparser` too. `ruum-dbengine` now also uses the workspace dependencies `sqlx` and
  `tracing` (card E-2).

## Dependencies added in wave B

- `unicode-normalization` (workspace, nodes area: NFC names).
- ruum-core uses the existing workspace dependencies `similar`, `quick-xml` and `image` (diff
  plugins). ruum-mcp, ruum-cli and ruum-webdav use workspace dependencies only (`rmcp`, `clap`,
  `dav-server`, ...; see their `Cargo.toml`). Web: `@noble/hashes` (BLAKE3 in the browser).
