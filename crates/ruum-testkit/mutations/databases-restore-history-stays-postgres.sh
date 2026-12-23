# An in-place restore leaves the migration history as it was, so a publish skips a migration whose
# schema the restore removed (card MAIL-1, DATABASES-5). Needs DATABASE_URL.
DESCRIPTION="the Postgres restore does not correct the migration history"
FILE="crates/ruum-core/src/databases/backups/store.rs"
PERL='s/if ok && job\.source == job\.target \{/if ok \&\& job.source != job.target {/'
TESTS="-p ruum-core --lib databases::backups::tests::postgres_a_restore_point_keeps_its_facts -- --exact"
PLACEHOLDER=0
