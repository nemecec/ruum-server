-- A hook delivery no longer holds its journal entry (card ERASE-1, Kimi review 2). The journal is
-- kept for 90 days, and a delivery row stays longer: the providers ask it whether a node is a copy,
-- and a delivery that still fails must not go. With the foreign key the first old entry of a
-- typed node would stop the deletion of the journal of its space for good. `seq` stays: it orders the
-- deliveries of a node.
--
-- Expand only (design 12.7, decision 42): the previous release writes the entry before its
-- deliveries in one transaction and does not need the constraint.
--
-- Locks: dropping the constraint needs both tables for this step alone. The step reads no rows, but
-- first it waits for the open transactions on both tables, and new reads and writes of them wait
-- behind it. A change of a typed node writes its journal entry and then its deliveries, so the step
-- locks in the same order: `alter table` alone would take them the other way round, and the
-- person's change would end with `deadlock detected`. The delivery worker holds its row while it
-- calls a provider (up to 30 s). So each of the two waits ends after 5 s (provisional): then the step
-- fails, nothing has changed, the old release goes on, and the step can run again.
set local lock_timeout = '5s';
lock table journal, provider_deliveries in access exclusive mode;
alter table provider_deliveries drop constraint provider_deliveries_tenant_id_seq_fkey;
