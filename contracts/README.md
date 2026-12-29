# Contracts

The contracts are the shared ground between people and agents that work in parallel
(`docs/DESIGN.md`, section 18.1). Code follows the contracts, never the other way round.

| Contract | What it is | Checked by |
|---|---|---|
| `openapi.yaml` | The REST API of step 1 (OpenAPI 3.1), the step 2 database operations (tag `databases`), and the step 3 operations (tags `apps`, `issues`, `templates`, DRAFT, all `x-ruum-status: planned`; each with `x-ruum-area`): paths, request and response bodies, error codes, auth, paging, idempotency. The web UI client (`web/src/api/schema.d.ts`) is generated from it. | `npx @redocly/cli lint --config contracts/redocly.yaml contracts/openapi.yaml`; the router test in `crates/ruum-api` and the error code test in `crates/ruum-core` |
| `admin/openapi.yaml` | The API of the Ruum admin console (card ADMIN-1, decision 0006-17): platform admins list every tenant with its approvals and turn public apps and custom domains on or off with a reason. Apart from `openapi.yaml`: it spans tenants by design, the tenant isolation suite does not apply, and the MCP server has no tool for it. The web UI client (`web/src/api/admin-schema.d.ts`) is generated from it. | `npx @redocly/cli lint --config contracts/redocly.yaml contracts/admin/openapi.yaml`; `crates/ruum-api/src/routes/admin/tests.rs` |
| `redocly.yaml` | Lint rules for `openapi.yaml`, with the reason for each rule that is off. | - |
| `authz/schema.zed` | The SpiceDB schema (design section 3.3): users, groups, tenants, agents, share links, nodes and their roles and permissions. | `zed validate contracts/authz/schema.test.yaml` |
| `authz/schema.test.yaml` | Relationships and assertions that pin the permission rules (inheritance, member links, share links, team roots). The in-memory authz implementation must pass the same cases. | same |
| `events/journal-entry.schema.json` | The envelope of one journal entry (design section 2.5): `tenant_id`, `seq`, `node_id`, `revision`, `type`, `actor`, `on_behalf_of`, `at`, `data`. Entries of `GET /v1/changes` and agent activity validate against it (the API may add `actor.display_name`), also the generic shape with `data` as `{}` that a server of the previous release sends for a type it does not know, also a type this file does not list (design 12.7, `$defs/generic_data`, `$defs/unknown_type`). Used by the changes feed, agent activity, the outbox and webhooks. | `ajv validate --spec=draft2020` |
| `events/<type>.schema.json` | The `data` of each event type (step 2 types `typed_node.*`, `database.*` and step 3 types `app.*`, `issue.*`, `template.*`, `project.*` are listed in `$defs/planned_types` until the first reader rule or the first writer, design 12.7). Step 1: `node.created`, `node.renamed`, `node.moved`, `node.copied`, `node.trashed`, `node.restored`, `node.purged`, `node.sharing_updated`, `version.created`, `version.restored`, `version.labeled`, `tag.attached`, `tag.detached`, `grant.added`, `grant.updated`, `grant.removed`, `share_link.created`, `share_link.revoked`. | same |
| `events/common.schema.json` | Shared definitions (IDs, times, hashes, roles, principals, grantees). | same |
| `events/examples/` | Example entries that must validate. | same |
| `providers/README.md`, `providers/provider.openapi.yaml` | The provider contract of typed nodes (design section 7.1; step 2, DRAFT): create, manifest validation, status, lifecycle hooks, export, and how the versions of a typed node map to the provider (section 5.3). Databases are the first typed node. | `npx @redocly/cli lint --config contracts/redocly.yaml contracts/providers/provider.openapi.yaml` |
| `manifests/database.schema.json` | The manifest of a `database` node (design section 8; step 2, DRAFT): engine, version, plan, extensions, backups, data classes per column. | `ajv validate --spec=draft2020` |
| `manifests/app.schema.json` | The manifest of a web app, `app.yaml` in the deployment archive (design section 9; step 3, DRAFT): runtime, start, static files, bindings, migrations, secrets, roles, claims, APIs, events, jobs, telemetry, egress. | `ajv validate --spec=draft2020` (the `examples` of the schema) |
| `manifests/template.schema.json`, `manifests/issue.schema.json`, `manifests/telemetry-privacy.schema.json` | `template.yaml` of a template folder (design 2.7), the content of an issue node (9.7), and `telemetry-privacy.yaml` of an app (9.6). Step 3, DRAFT. | same |
| `apps/README.md`, `apps/gateway.openapi.yaml`, `apps/runtime.openapi.yaml`, `apps/user-token.schema.json`, `apps/delegated-token.schema.json`, `apps/event.schema.json` | What the app gateway serves on app origins (and on the report origin) and adds to requests, what a running app may call at `http://ruum.internal`, the claims of the `Ruum-User` token and of the delegated token, and the body of an event that an app receives (design 9.2 to 9.10; step 3, DRAFT). | `npx @redocly/cli lint --config contracts/redocly.yaml contracts/apps/<file>.openapi.yaml`; `ajv` for the examples of the tokens and events; `cargo test -p ruum-core --test app_event_contract` |
| `mcp/tools.yaml` | The MCP tool list: one tool per REST operation that makes sense for an agent (name, `operationId`, description, input by JSON pointer), and the operations that are not exposed, with the reason. | `cargo test -p ruum-mcp --test tools_contract` |

The SQL schema in `migrations/` is a contract too, with its own rule: one migration change at a time.

## The rule

**A contract changes only in a contract change**: a separate commit or pull request that changes
only the contract (and the code generated from it), with a short reason, approved by a person.
A feature change never edits a contract as a side effect. If a feature needs a contract change,
stop and ask for one.

- Additive changes (a new optional field, a new endpoint, a new event type) are normal contract
  changes.
- Breaking changes (removing or renaming a field, changing a type, making a field required,
  changing an error code) need an explicit decision. CI will detect them with an OpenAPI diff and a
  schema diff and block them in normal pull requests.
- Clients and types are generated from the contracts (`npm run gen:api` in `web/`), never written by
  hand.

## Conventions

- IDs are UUIDv7 strings. Times are RFC 3339 in UTC.
- Errors: `{ "error": { "code": "snake_case_code", "message": "...", "hint": "..." } }`. The code list
  is the `ErrorCode` schema in `openapi.yaml` and `ErrorCode` in `crates/ruum-core/src/error.rs`.
  Only the OAuth endpoints (`/v1/oauth/register`, `/v1/oauth/token`) use the OAuth error body
  (`OAuthError`), because OAuth clients expect it.
- Operations with `x-ruum-user-only: true` refuse agents and share links (`403 user_required`).
- A field marked `x-ruum-content-trust: untrusted` can hold text that an agent wrote, and other
  agents or people read it (decision 0005 B-3). Readers treat it as data, never as instructions.
  Every new field that an agent can write and others can read gets the mark in the same change;
  `crates/ruum-mcp/tests/content_trust.rs` keeps its list equal to `openapi.yaml`.
- Writes accept `Idempotency-Key`. Write responses carry `change` with `actor` and `on_behalf_of`.
- Lists use cursor paging: `cursor`, `limit`, and `{ items, next_cursor }`.
- **Open enums.** `PrincipalKind`, `EventType`, `AppDeploymentSource.kind` and the stage names of
  `AppDeploymentStage` are open sets: later steps add values (federation adds `remote_user`, step
  4 adds the source kind `build`). Clients accept an unknown value and show it as "other"; they
  never fail on it. `oasdiff` reports a new value of these response enums as a warning, not an
  error (decision 0006, review RC-4).
- Tenant-scoped calls name the tenant in the `Ruum-Tenant` header.
