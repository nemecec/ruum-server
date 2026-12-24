# The restore point of a write grant is made next to a running migration: its facts can name a
# migration that its snapshot does not have (card MAIL-1, DATABASES-5).
DESCRIPTION="a write grant takes its restore point without the migration lock"
FILE="crates/ruum-core/src/databases/access/grants.rs"
PERL='s/_migrations = Some\(self\.lock_snapshot_source\(ctx\.tenant, node\)\.await\?\);/let _: \&mut Option<()> = \&mut _migrations;/'
TESTS="-p ruum-core --lib databases::migrations::tests::a_write_grant_waits_for_a_running_migration -- --exact"
PLACEHOLDER=0
