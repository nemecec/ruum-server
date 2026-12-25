# A database that goes to the trash while it is made is reported as ready (card DBCOPY, P-20).
# Security rule: a database in the trash ends suspended and never serves.
CARD="DBCOPY"
DESCRIPTION="report_committed ignores the trash"
FILE="crates/ruum-core/src/databases/provider.rs"
PERL='s/made_status\(target, generation, Some\(version\), trashed, message\.clone\(\)\)/made_status(target, generation, Some(version), false, message.clone())/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::a_copy_trashed_on_the_way_ends_suspended -- --exact"
PLACEHOLDER=0
