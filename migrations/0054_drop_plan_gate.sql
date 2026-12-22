-- The contract step of the plan gate (card CORE-3, backlog T-332; migration 0044, card PLAN-2c).
--
-- Migration 0044 added the trigger `tenants_plan_gate`: it refused a change of `tenants.plan` by
-- a transaction that did not set `ruum.plan_change` to `gated`, so that a server of the release
-- before card PLAN-2 (no limit lock, no version grace) could change no plan while it ran next to
-- the release with 0044.
--
-- Why it can go now (design 12.7, decision 42: every migration keeps the previous release
-- working). The previous release is the one on staging, 3ab39b5a (run 39). It has the limit
-- lock, the grace and the code gate `RUUM_PLAN_DOWNGRADES`, and its chart sets that to `on`. Its
-- plan change still runs `set_config('ruum.plan_change', 'gated', true)`; without the trigger
-- nobody reads that setting, and the call stays valid (a custom setting needs no declaration).
-- So 3ab39b5a changes plans the same way before and after this migration, in the rollout and
-- after a rollback to it. The trigger only ever stopped releases before run 38; design 12.7 keeps
-- one release back, not two. A rollback past run 38 has no guard in the database any more: such
-- a server changes plans without the limit lock and prunes versions without the grace, so it
-- needs a check by hand first (0044: never while a tenant has an active grace), and no plan
-- change while it runs. The gate in the code (`RUUM_PLAN_DOWNGRADES`) stays.
--
-- `drop trigger` takes an exclusive lock on `tenants` for a moment.

drop trigger tenants_plan_gate on tenants;
drop function ruum_tenant_plan_gate();
