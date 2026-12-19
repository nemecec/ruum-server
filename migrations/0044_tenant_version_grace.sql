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
-- Release rule (Kimi review of PLAN-2, finding 2): a server of the previous release prunes by the
-- plan alone, as before this card. While servers of both releases run (the rollout of this
-- release), or after a rollback to the previous release while a grace is active, a save on an
-- old server can delete versions before the stated date. So: no plan change that lowers a
-- version limit during the rollout of this release, and no rollback to the previous release
-- while a tenant has an active grace (`select count(*) from tenants where version_grace_until >
-- now()`); the deploy notes of the integration say so.

alter table tenants add column version_grace_until timestamptz;
alter table tenants add column version_grace_days integer;
alter table tenants add column version_grace_count integer;
