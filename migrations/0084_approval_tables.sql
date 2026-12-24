-- The tables that a destructive statement or a schema change of an agent names (card A2W;
-- `DatabaseApproval.tables`), for the person who decides the request. They are names of the
-- tenant's schema, as the statement gives them; never a value.
--
-- Expand only (design 12.7, decision 42): a column with a constant default, so no row is
-- rewritten. The previous release does not name the column: its requests get the empty list, and
-- the page then shows the statement without the names.
--
-- The change takes a short exclusive lock on the table. `lock_timeout` ends the step instead of
-- letting every request wait behind it; the next run of the step tries again.
set local lock_timeout = '10s';
alter table database_approvals add column tables text[] not null default '{}';
