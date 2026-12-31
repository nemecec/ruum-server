# Rule: a save that holds for one node revision writes nothing at another. Needs DATABASE_URL.
DESCRIPTION="the Postgres commit does not compare the node revision"
FILE="crates/ruum-core/src/blobs/postgres.rs"
PERL='s/if if_revision\.is_some_and\(\|r\| r != locked_target\.revision\) \{/if if_revision.is_some_and(|r| r != locked_target.revision) \&\& false {/'
TESTS="-p ruum-core --lib blobs::conformance::postgres_preconditions_stop_lost_updates -- --exact"
PLACEHOLDER=0
