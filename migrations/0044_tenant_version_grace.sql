-- The grace period of version history after a smaller plan (card PLAN-2, backlog T-316).
--
-- Expand only (design 12.7, decision 42): three new nullable columns of `tenants`. The previous
-- release does not read or write them; its inserts leave them null, and its plan changes do not
-- set them (it keeps the old behaviour: older versions go at the next save of each file).
--
-- A plan change of the platform admin that lowers `version_days` or `version_count` sets
-- `version_grace_until` to the change plus 30 days, and `version_grace_days` and
-- `version_grace_count` to the version limits before the change (null: no limit). Until that
-- time, the version policy keeps what the larger of the two limits keeps, so no version goes
-- before the stated date. After it, the plan's own limits apply. A grace is active only while
-- `version_grace_until` is set and in the future; the two limits are read only then.
--
-- Release rule (Kimi review of PLAN-2, finding 2; Kimi re-checks on the run 38 main and of card
-- PLAN-2c): a server of the previous release prunes versions by the plan alone, reads the plan
-- before it takes its lock when it registers an agent, and re-enables agents with no limit check.
-- While servers of both releases run (the rollout of this release), or after a rollback to the
-- previous release, a plan change that lowers any limit can leave a space above its new plan
-- (also a count-only change of a `RUUM_PLAN_LIMITS` table) or delete versions before the stated
-- date. Two gates close that window:
--
-- - In the database (below), for the servers of the previous release: a trigger refuses every
--   change of `tenants.plan` by a transaction that has not set `ruum.plan_change` to `gated`.
--   Only this release's plan change sets it (`tenants::postgres` `set_plan_audited`), and only
--   after its own gate let the change through. So a server of the previous release can change
--   no plan at all once this migration ran: its admin request fails with an internal error and
--   writes nothing (fail closed). No other code of either release updates `tenants.plan`; new
--   tenants are inserted, which the trigger does not see.
-- - In this release's code: the server setting `RUUM_PLAN_DOWNGRADES` is `paused` when unset,
--   and then every plan change with a lower limit is `409` with the hint
--   `plan_downgrades_paused` (`crates/ruum-core/src/admin/plan.rs`). The operator sets it to
--   `on` only after the rollout of this release has ended (no server of the previous release
--   runs), and sets it back to `paused` before a rollback to the previous release.
--
-- No rollback to the previous release while a tenant has an active grace (`select count(*) from
-- tenants where version_grace_until > now()`). The deploy notes of the integration say so. A
-- later release may drop the trigger (contract) once no release without the gate can run.

alter table tenants add column version_grace_until timestamptz;
alter table tenants add column version_grace_days integer;
alter table tenants add column version_grace_count integer;

-- The plan gate of the previous release (see above). Invoker rights: it reads only the setting
-- of the transaction that fires it.
create function ruum_tenant_plan_gate()
returns trigger
language plpgsql
set search_path = pg_catalog, pg_temp
as $$
begin
    if coalesce(current_setting('ruum.plan_change', true), '') <> 'gated' then
        raise exception 'a change of tenants.plan needs the plan gate of card PLAN-2 (ruum.plan_change)'
            using errcode = 'insufficient_privilege';
    end if;
    return new;
end
$$;

create trigger tenants_plan_gate
    before update of plan on tenants
    for each row
    when (old.plan is distinct from new.plan)
    execute function ruum_tenant_plan_gate();
