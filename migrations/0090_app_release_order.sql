-- The releases that are there already get the order in which they went live (card IMAGE-LIFE). The
-- trigger of the migration before this one keeps it for new releases.
--
-- The order comes from the journal, which has one number after the other: only a release whose time is
-- not after the one before it changes. The retention deletes the oldest entries of the journal: a release
-- without an entry went live before each one that has its entry, and those without keep the order of
-- their times. Data only; no table is locked, so apps are served and published
-- while this runs, also by the previous release. Only the apps that have such a release are locked
-- (their row in `apps`, which every release of an app takes first), until the end of this migration.
--
-- `app_deployments` and `journal` force row-level security; the migration works on all tenants.
select set_config('ruum.system', 'on', true);

do $$
declare
    a record;
begin
    for a in
        with releases as (
            select d.tenant_id, d.app_node_id, d.id, d.created_at, j.seq
            from app_deployments d
            left join lateral (
                select min(e.seq) as seq from journal e
                where e.tenant_id = d.tenant_id and e.node_id = d.app_node_id
                and e.type = 'app.deployed' and e.data->>'deployment_id' = d.id::text
                and e.data->>'environment' = 'live'
            ) j on true
            where d.environment = 'live' and d.version_id is not null
        ), pairs as (
            select tenant_id, app_node_id, created_at, lag(created_at) over (
                partition by tenant_id, app_node_id order by seq nulls first, created_at, id) as before
            from releases
        )
        select distinct tenant_id, app_node_id from pairs where created_at <= before
        order by tenant_id, app_node_id
    loop
        -- A release that runs now ends first, and the next one comes after the new order.
        perform 1 from apps
            where tenant_id = a.tenant_id and node_id = a.app_node_id for no key update;
        with releases as (
            select d.id, d.created_at, j.seq
            from app_deployments d
            left join lateral (
                select min(e.seq) as seq from journal e
                where e.tenant_id = d.tenant_id and e.node_id = d.app_node_id
                and e.type = 'app.deployed' and e.data->>'deployment_id' = d.id::text
                and e.data->>'environment' = 'live'
            ) j on true
            where d.tenant_id = a.tenant_id and d.app_node_id = a.app_node_id
            and d.environment = 'live' and d.version_id is not null
        ), placed as (
            select *, row_number() over (order by seq nulls first, created_at, id) * interval '1 microsecond' as place
            from releases
        ), ordered as (
            -- Each release at its own time, or 1 microsecond after the (new) time of the one before
            -- it: t(i) = max(created_at(i), t(i-1) + 1), which is the running maximum of
            -- created_at(k) - k, plus i.
            select *, place + max(created_at - place) over (
                order by seq nulls first, created_at, id rows between unbounded preceding and current row) as went_live
            from placed
        )
        update app_deployments d
        set created_at = o.went_live, published_at = o.went_live
        from ordered o
        where d.tenant_id = a.tenant_id and d.id = o.id and o.went_live <> o.created_at;
    end loop;
end
$$;

-- A rebuild whose server stopped after the move and before its end has no `new_digest`. The audit entry,
-- written with the move, names the image (`moved_to`, the migration before this one). Its time does not
-- count: it comes from the clock of a server.
update app_image_heals h set moved_to = a.data->>'new_digest'
from audit a
where h.new_digest is null and h.moved_to is null
and a.tenant_id = h.tenant_id and a.action = 'app.image_rebuilt' and a.data->>'rebuild_id' = h.id::text;

select set_config('ruum.system', '', true);
