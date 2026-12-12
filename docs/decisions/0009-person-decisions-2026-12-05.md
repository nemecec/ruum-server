# 0009: decisions of the person, 2026-12-05 and 2026-12-06

Decided by the person in chat with the orchestrator, after the run 23 digest (source:
`ruum-server-wt/panel/person-decisions-2026-12-05.md`). Not provisional. Built in run 24 where a
card is named; the integration of run 24 wrote this record and the design text it changes. The
details marked "integration choice" were left open by the cards and chosen by the design and
the person's earlier decisions; the run 24 digest lists them for the person to confirm.

1. **App addresses are scoped to the workspace (changes decision 0006-16, `retired_app_slugs`).**
   A deleted app's address may be given to another app **of the same workspace** when a person of
   that workspace chooses it, after a clear warning that old links and bookmarks will reach the
   new app. Never by another workspace: an app host is `<app>.<workspace slug>.<apps domain>`, so
   another workspace's slugs are never visible and never a reason to refuse. Optionally, the old
   address shows a "moved" page that points to the new address (the workspace's choice). Built in
   card ADDR-1 (migration `0029_app_address_reuse.sql`; `createApp` with
   `reuse_retired_address`, `listRetiredAppAddresses`, `setAppMovedFrom`). Choices of the card,
   accepted by its reviews: agents get `403 user_required` (a person chooses); the person needs
   `manage` on the parent folder and to be a member, admin or owner; the moved page is a plain
   link to the root of the new address, `200` for `GET`/`HEAD` and `410` otherwise, **never a
   redirect** (a redirect would carry the path and query, such as sign-in codes, to another app);
   a trashed app keeps its slug. Tenant slugs are still never reused. Text: `docs/STEP3.md`
   "Host names and slugs". Open for the person: whether the warning also says that the new app
   can read what the old app stored in its visitors' browsers (backlog P-166).
2. **No per-app cap on open previews; a workspace limit on running sandboxes and builds instead
   (T-129 closed as "won't do").** Card LIM-1. Per workspace, at most N sandbox instances run or
   start at once (live apps and previews together, node22 only; static apps run none) and at most
   M builds run at once. A request to an instance that already runs is never refused. A start or
   a wake over the limit gets the gateway's own "over limit" page (`503`, `Retry-After: 60`, names
   no app and no space). A preview build over the limit **waits** (stage `build` is `pending` with
   `workspace_limit_reached`, polled every 3 s, failed after 15 minutes); a publish answers
   `429 workspace_limit_reached` with `Retry-After: 30`. An instance stops counting when a sweep
   sees it scaled to zero or its running time runs out (about 20 minutes after its last request
   with the default idle time of 15 minutes). Enforced under a per-workspace database lock, so two
   server replicas cannot both pass. Server settings `RUUM_WORKSPACE_MAX_SANDBOXES` (default 4)
   and `RUUM_WORKSPACE_MAX_BUILDS` (default 1); a workspace override in `tenants.max_sandboxes` and
   `tenants.max_builds` (operator SQL only, migration `0026_workspace_limits.sql`).
   **The defaults are provisional until the person confirms them**: they come from the staging
   capacity arithmetic in `deploy/staging/README.md` (about 10 node22 sandboxes in all on three
   cx23 nodes after the N-1 rule), not from a new measurement (memory rule: limits come from
   measurements and are chosen with the person). Accepted residuals (integration choice, by the
   card's text "live and previews together"): previews that someone opens can make the same
   workspace's live app answer "over limit" at its next wake after scale to zero; visitors of a
   workspace's public apps can fill that workspace's places (only that workspace is affected);
   a build slot is freed when Kubernetes **accepted** the pod deletion, so the pod can run for up
   to its graceful stop time after the slot is reused; a start check whose stop keeps failing
   holds the slot until the server process ends (backlog T-143, T-144).
3. **The trash has no scan cap (T-133).** The trash works with any number of trashed items: it
   pages, and never answers a lasting `503`. Card LIM-1: `rules::TRASH_SCAN_BUDGET` (5000, then
   `503`) became the page size `rules::TRASH_SCAN_PAGE` (1000): when a page of the trash by type
   runs out of checked rows, the answer has the rows found (also none) and a cursor to go on.
   Accepted trade-off (integration choice, Kimi accepted it for the card): that cursor can name
   the ID and trash time of a trashed node the caller may not manage (it stays inside the tenant
   and needs at least 1000 hidden trashed apps); sealed cursors are backlog T-142.
4. **The "app.yaml asks for public access" note (P-161)** shows only to people with `configure`
   on the app, with a dismiss per app. Card LIM-1. Integration choice: the dismissal is stored per
   browser (`localStorage`, per user and app), because the server's preferences store holds only
   the locale; the note comes back when a new live version asks for public access again.
5. **A new version of an existing app from another folder.** The API supported it; the web UI now
   offers "Update an app from this folder..." on a folder and "Use another folder..." on the app,
   with the same review step as a new app, and shows which folder each version came from. Card
   APP-2 (web only, no server permission change: the person needs the right to deploy the app and
   to read the folder, as before).
6. **Messages name the item type** (en and et): one file "fail", one folder "kaust", several of
   one type "3 faili" / "2 kausta"; "fail või kaust" / "file or folder" (plural "items") only for a
   mix or an unknown type. The glossary item row has the rule. Card ET-KIND, which also did the
   Estonian pass over the 29 `machine` messages of run 23 (P-164 closed).
7. **Wording** (already on `main` before run 24, glossary updated): "Lubatud võimalused" for
   approvals (P-155); "saladus" for app secrets; "fail või kaust" instead of "üksus"; the personal
   space named with the plain name (P-152); the four item roles as a group are "access level" /
   "ligipääsu tase", never "role" / "roll" (agent access: "Highest access level" / "Kõrgeim
   ligipääsu tase").
8. **Right click on the name link keeps hiding the browser's menu (P-163 closed as "keep").** The
   orchestrator's default, like Drive; the person did not ask to change it.
9. **Step order.** After run 24, finish step 3 without waiting for the person: milestone M4
   issues and reports, template setup, custom domains, app API keys, project publication as far
   as the design allows (item 10), and database restore points.
10. **Public projects: V-1a now (changes design 9.9, 2026-12-06).** Before restricted folders, a
    narrower V-1a: only items **without children** can be made public: an app node, and a
    database node through its public schema. Never a folder, never issues (and no repo before
    step 4). The public grant stays per item (`viewer@user:*` or `viewer@anonymous:*` on the item),
    never on the project folder, so no later node can inherit it. The full public project (the
    checklist with issues and the private parts protected by the tree) still waits for restricted
    folders. Card V-1a (planned for run 27). Text: `docs/DESIGN.md` 9.9 and `docs/STEP3.md`
    "Public projects".
    Note (card V-1b, run 31): a database node has branch child nodes, so a database is not made
    public with `viewer`. It gets the separate relation `public_schema_reader` (`@anonymous:*` or
    `@user:*`), whose permission `read_public_schema` is not part of `view` or `query_read` and is
    not inherited through `parent`. Branches never become readable and guests of the tenant get
    nothing more than the public. Public reads use the additive `queryPublicDatabase` path: only
    the tables of the public schema, `personal` and `secret` columns always as the hidden marker,
    a timeout, a row cap, rate limits per visitor and per database, and a short cache.
