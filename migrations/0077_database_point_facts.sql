-- The facts beside the data that must follow it (card MAIL-1; findings DATABASES-2, DATABASES-4
-- and DATABASES-5).
--
-- 1. A restore point keeps the classes that people had confirmed and the migrations that were
--    applied when it was made. A restore gives them back with the data: a column that was
--    `secret` stays `secret`, and the migration history says what the schema holds.
--    - `column_classes`: a JSON list of `databases::classes::kept::KeptClass` (names, the column
--      identity, the class, who confirmed it and when; never a value).
--    - `applied_migrations`: the IDs of the `applied` rows of `database_migrations`.
--    Null in both: the point is from before this release, so its facts are not known. A restore
--    of such a point leaves the history as it is and takes the classes of today only. Points
--    live 7 days, so this ends by itself.
-- 2. A masked branch keeps, for each column, the class that its data was masked with
--    (`mask_plan`: a JSON list of `databases::classes::kept::MaskedColumn`). When the class on
--    the live database becomes stricter later, the platform sees that the branch still holds
--    clearer values. Null: not a masked branch, or one from before this release.
--
-- Expand only (design 12.7, decision 42): nullable columns without a default, so no table is
-- rewritten. The previous release does not read them, and its inserts leave them null.
alter table database_restore_points add column applied_migrations uuid[];
alter table database_restore_points add column column_classes jsonb;
alter table databases add column mask_plan jsonb;
