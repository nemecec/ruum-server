# Card ERASE-1. Rule: a dry run changes nothing. Needs DATABASE_URL.
DESCRIPTION="a dry run deletes"
FILE="crates/ruum-core/src/retention.rs"
PERL='s/if mode == Mode::DryRun \{/if mode == Mode::DryRun \&\& limits.batches == 0 {/'
TESTS="-p ruum-core --lib retention::tests::each_record_goes_at_its_time -- --exact"
PLACEHOLDER=0
