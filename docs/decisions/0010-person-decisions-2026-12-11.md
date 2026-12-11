# 0010: decisions of the person, 2026-12-11

Decided by the person in chat with the orchestrator (source:
`ruum-server-wt/panel/person-decisions-2026-12-11.md`). Not provisional. Built in run 28 where a
card is named.

1. **Public role of a public app (P-188, T-194; changes design 9.9).** An app has an explicit
   **public role** (`public_role`): the app role that visitors who are not members (anonymous
   visitors and signed-in outsiders) get when the app is open to everyone (`access: public`,
   while the tenant's public-apps approval holds). It is set in `app.yaml` (`public_role`) and
   can be changed in the app's settings (`updateAppSettings`, `public_role`) by people who may
   configure the app (`manage`); it must name a role the app declares. The default is **no role**
   (`null`, empty `roles` claim, fail closed). The app's `default` role (for people who can use
   the app) is **never** given to the public. Members keep their normal roles (explicit grants, or
   the app's `default` role). The "Open to everyone" confirmation and the app's Access settings
   name the public role in plain words ("Visitors without an account get the role \<name\>" /
   "Visitors without an account get no role"). An agent's `app.yaml` may declare `public_role`,
   but it takes effect only through the same person-approved path that opens the app (APP-1
   rules): never on an agent's publish, never from an agent's preview or agent-written `app.yaml`,
   and never through `updateAppSettings` by an agent (`403 user_required`). Card PUBROLE-1, run
   28. Text: `docs/DESIGN.md` 9.9 and `docs/STEP3.md` "Public projects".
