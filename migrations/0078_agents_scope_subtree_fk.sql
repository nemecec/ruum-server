-- A purge may delete the folder that is the scope of an agent (card FILES-SAFE, AUTHZ-6).
--
-- Contract step (design 12.7, decision 42): this drops a constraint and no data. `agents` kept a
-- foreign key from `(tenant_id, scope_subtree)` to `nodes`, so the purge of a folder was refused
-- while any agent had it, or a folder inside it, as its scope, also an agent whose owner left.
-- Nobody could lift that. Without the key the purge goes through and the agent keeps the ID of
-- the purged folder. IDs are never used again and nothing is inside that folder, so the agent
-- reaches nothing.
--
-- Not `on delete set null`: a null scope is the whole tenant, so a purge would widen the rights of
-- the agent. No new flag column either: a server of the previous release would not read it.
--
-- The previous release keeps working, also after a rollback. It reads the kept ID as a folder that
-- nothing is inside. Its own purge still refuses such a folder before the delete. Only its answer
-- to `registerAgent` and `updateAgent` changes: a scope that is no node of the tenant (an unknown
-- ID, or one of another tenant) is stored instead of `404`; such an agent reaches nothing.
--
-- No row is read or written, but the statement needs an exclusive lock on `agents` and `nodes`, and
-- while it waits for one, all other work on the two tables waits behind it. The migration step has no
-- `lock_timeout` (card CORE-3), so a long transaction (a large purge) would stop every tenant until it
-- ends. So each try waits 2 seconds at most, gives its locks back and pauses for 3 seconds, in which
-- the others go on. After 60 tries (about 7 minutes at most) the migration fails, nothing has changed, the
-- previous release keeps serving, and the step can run again.
do $$
begin
  for attempt in 1..60 loop
    begin
      perform set_config('lock_timeout', '2s', true);
      alter table agents drop constraint agents_tenant_id_scope_subtree_fkey;
      return;
    exception when lock_not_available or deadlock_detected then
      -- The end of this block gave back the locks of the try.
      if attempt = 60 then
        raise;
      end if;
    end;
    perform pg_sleep(3);
  end loop;
end
$$;
