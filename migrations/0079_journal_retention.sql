-- The end of old records (card ERASE-1, decision 0011-1): the audit log one year, the network
-- address and browser in it 90 days, the journal and the database query log 90 days. The sweep
-- is `ruum_core::retention`. It starts in dry-run mode (`RUUM_RETENTION`): it counts and deletes
-- nothing until the setting is `on`.
--
-- 1. `journal_anchors`: what the changes feed still needs of the entries that the sweep deletes.
--    The feed decides who may learn about a trashed or purged node from the journal: where the
--    node was, who held a grant, what a publication opened. For each node this table keeps the
--    newest of these facts from the deleted part of the journal, one row per slot:
--      'parent'       where the node is (and whether it is in the trash)
--      'member_link'  the target of a member link
--      'grant:<id>'   a grant to a user that still holds; or its end (type 'grant.removed', the ID
--                     only) while the node is in the trash and earlier states are kept
--      '<slot>@<seq>' an earlier 'parent' or 'grant:<id>' of a node that is in the trash: the feed
--                     asks who had access before the trash. A restore removes these rows and the
--                     ends of grants
--      'publication'  the audience and items of a project publication
--      'purged'       a mark: the entry of the purge went; the sweep removes the rows of the nodes
--                     below in steps, then the mark
--    `data` holds IDs, roles and kinds only: no name, no address and no actor. The rows of a node
--    go when the entry of its purge goes. No answer of the API shows a row of this table.
-- 2. `journal_addresses`: the email address of an email grantee, by the ID of the grant or of the
--    app role grant. New journal entries name the grant and not the address, so one row holds the
--    address and not many entries. It goes 90 days after the last entry that names the grant.
--
-- Expand only (design 12.7, decision 42): two new tables. The previous release reads entries
-- without an address already (the changes feed leaves it out for most callers). Its undo of an
-- agent's removal of an email grant cannot find the address of such an entry; that
-- lasts only while both releases run, or after a rollback.

create table journal_anchors (
    tenant_id   uuid not null references tenants (id),
    node_id     uuid not null,
    slot        text not null check (length(slot) between 1 and 64),
    seq         bigint not null,
    type        text not null,
    at          timestamptz not null,
    parent_id   uuid check (parent_id is null or slot = 'parent'),   -- the folder of the node
    data        jsonb not null,
    primary key (tenant_id, node_id, slot)
);
-- The nodes below a purged folder (their rows go with it).
create index journal_anchors_parent_idx on journal_anchors (tenant_id, parent_id)
    where parent_id is not null;
create index journal_anchors_purged_idx on journal_anchors (tenant_id, node_id)
    where slot = 'purged';

create table journal_addresses (
    tenant_id       uuid not null references tenants (id),
    grant_id        uuid not null,
    email           text not null,
    last_named_at   timestamptz not null,     -- `at` of the newest entry that names the grant
    primary key (tenant_id, grant_id)
);
create index journal_addresses_age_idx on journal_addresses (tenant_id, last_named_at);

do $$
declare
    t text;
begin
    foreach t in array array['journal_anchors', 'journal_addresses'] loop
        execute format('alter table %I enable row level security', t);
        execute format('alter table %I force row level security', t);
        execute format(
            'create policy tenant_isolation on %I
                 using (tenant_id = ruum_current_tenant() or ruum_is_system())
                 with check (tenant_id = ruum_current_tenant() or ruum_is_system())', t);
    end loop;
end
$$;
