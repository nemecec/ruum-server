-- Keep the audit references of grants, migrations and restores after reclaiming the snapshot.
alter table database_restore_points add column dropped_at timestamptz;
create index database_restore_points_live_idx on database_restore_points
    (tenant_id, node_id, at desc, id desc) where dropped_at is null;
create index database_restores_newest_idx on database_restores(tenant_id, node_id, created_at desc, id desc);
create index database_restores_running_idx on database_restores(tenant_id, target_node_id)
    where finished_at is null;
-- A recovery claims an unfinished restore before it rolls back; the worker of the restore then
-- may no longer settle it (review D-4).
alter table database_restores add column recovery_claimed_at timestamptz;

-- The first ready report closes the interval during which a masked branch held real values.
alter table databases add column first_ready_at timestamptz,
    add column restore_preparing boolean not null default false;
select set_config('ruum.system', 'on', true);
update databases d set first_ready_at = t.state_at
from typed_nodes t where d.tenant_id = t.tenant_id and d.node_id = t.node_id
    and d.branch_of is not null and t.observed_version is not null;

create function record_database_first_ready() returns trigger language plpgsql as $$
begin
    update databases set first_ready_at = new.state_at
    where tenant_id = new.tenant_id and node_id = new.node_id
        and branch_of is not null and first_ready_at is null;
    return new;
end;
$$;
create trigger record_database_first_ready after update of state on typed_nodes
    for each row when (new.type = 'database' and new.state = 'ready')
    execute function record_database_first_ready();
