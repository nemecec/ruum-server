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
-- Release rule (Kimi review of PLAN-2, finding 2; Kimi re-check on the run 38 main, finding 2): a
-- server of the previous release prunes versions by the plan alone, reads the plan before it
-- takes its lock when it registers an agent, and re-enables agents with no limit check. While
-- servers of both releases run (the rollout of this release), or after a rollback to the
-- previous release, a plan change that lowers any limit can leave a space above its new plan
-- (also a count-only change of a `RUUM_PLAN_LIMITS` table) or delete versions before the stated
-- date. So this release gates every plan change with a lower limit in code: the server setting
-- `RUUM_PLAN_DOWNGRADES` is `paused` when unset, and then such a change is `409` with the hint
-- `plan_downgrades_paused` (`crates/ruum-core/src/admin/plan.rs`). The operator sets it to `on`
-- only after the rollout of this release has ended (no server of the previous release runs),
-- sets it back to `paused` before a rollback to the previous release, and does not roll back to
-- the previous release while a tenant has an active grace (`select count(*) from tenants where
-- version_grace_until > now()`); the deploy notes of the integration say so.

alter table tenants add column version_grace_until timestamptz;
alter table tenants add column version_grace_days integer;
alter table tenants add column version_grace_count integer;
