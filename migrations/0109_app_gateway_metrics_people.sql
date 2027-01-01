-- Card W-3e: the automatic way back counts people and the errors of the app itself.
--
-- `people` are those of `sources` who are people (not agents, partner keys or other apps).
-- `error_people` are the people who got a 5xx answer of the app itself, never one of the gateway.
--
-- Expand only. A server of the release before inserts a slot without the two columns: they are 0,
-- and 0 never starts a rollback. The checks hold for its updates too: `sources` and
-- `error_sources` of a slot only grow.
--
-- The change reads the table once under an exclusive lock (it holds two hours of slots).
-- `lock_timeout` ends the step instead of letting the reports of the gateways wait behind it, and
-- the next run tries again.
set local lock_timeout = '10s';
alter table app_gateway_metrics
    add column people       bigint not null default 0,
    add column error_people bigint not null default 0,
    add constraint app_gateway_metrics_people_check
        check (people >= 0 and people <= sources
               and error_people >= 0 and error_people <= people
               and error_people <= error_sources);
