-- The parents of a column's table (card SQL-SAFE, deep review 1, SQL-3).
--
-- A read of a Postgres table returns the rows of its inheritance children and partitions too. The
-- platform took the class of the parent's column only, so a member's address in a child table
-- (`personal`) came back in clear from a parent with a `normal` column, also to the public.
-- `parent_rels` holds the `rel_oid`s of the direct parents of the column's table, so the query API
-- can take the strictest class of a column and of the same column in every descendant.
-- `follows_parent` marks a column that was born as a column of a child table (a new partition):
-- while no person confirmed it, it has the class of its parent and not `personal`.
--
-- Expand only (design 12.7, decision 42): both columns have a constant default, so Postgres does
-- not rewrite the table and the previous release goes on writing rows without them. A row that the
-- previous release writes again loses both values. Until the next catalog sync of this release the
-- classes of its database are then those of the previous release (a parent has its own class). That
-- sync reads the parents again, and the columns of the children count as attached later: they are
-- `personal` until a person confirms them. No table lock longer than the catalog change.
alter table database_columns
    add column parent_rels bigint[] not null default '{}',
    add column follows_parent boolean not null default false;
