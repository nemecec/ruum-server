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

alter table tenants add column version_grace_until timestamptz;
alter table tenants add column version_grace_days integer;
alter table tenants add column version_grace_count integer;
