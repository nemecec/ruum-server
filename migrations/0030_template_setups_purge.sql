-- Purging a project folder removes the setups that made it (card L-2; Kimi review of L-2,
-- round 3). `template_setups.project_node_id` (migration 0011) referenced `nodes` without an
-- action, so the purge of a project folder (`purgeNode`, `emptyTrash`, the trash retention)
-- failed on the foreign key once the folder had a setup row. The rows are history of the
-- project only; they go with it.
--
-- Expand only (design 12.7, decision 42): the same foreign key with `on delete cascade`. The
-- previous release never deletes a setup row and purges nodes as before; with this migration its
-- purge succeeds too. The new constraint is added `not valid` (no scan under the `alter table`
-- lock; every existing row satisfies it, it is the old constraint) and validated after.
alter table template_setups
    drop constraint template_setups_tenant_id_project_node_id_fkey,
    add constraint template_setups_project_node_fkey
        foreign key (tenant_id, project_node_id) references nodes (tenant_id, id)
        on delete cascade not valid;
alter table template_setups validate constraint template_setups_project_node_fkey;

-- The running setups of a tenant (the cap of `instantiateTemplate`, review L-2 change 3; Kimi
-- re-check 4): a partial index, so the count reads only the running rows and never the history.
-- Expand only: the previous release ignores it. The table is small (empty in every deployed
-- release), so the plain `create index` in the migration transaction is short.
create index template_setups_running on template_setups (tenant_id) where state = 'running';
