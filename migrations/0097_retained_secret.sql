-- A renamed column can require secret handling while it waits for confirmation.
set local lock_timeout = '10s';
alter table database_columns add column retained_secret boolean not null default false;
