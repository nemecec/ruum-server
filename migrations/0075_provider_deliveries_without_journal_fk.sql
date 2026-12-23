-- A hook delivery no longer holds its journal entry (card ERASE-1, Kimi review 2). The journal is
-- kept for 90 days, and a delivery row stays longer: the providers ask it whether a node is a copy,
-- and a delivery that still fails must not go. With the foreign key the first old entry of a
-- typed node would stop the deletion of the journal of its space for good. `seq` stays: it orders the
-- deliveries of a node.
--
-- Expand only (design 12.7, decision 42): the previous release writes the entry before its
-- deliveries in one transaction and does not need the constraint. The statement takes a short
-- exclusive lock on both tables and reads no rows.
alter table provider_deliveries drop constraint provider_deliveries_tenant_id_seq_fkey;
