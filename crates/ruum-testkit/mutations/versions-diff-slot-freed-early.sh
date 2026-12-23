# A diff gives its slot back while its plugin still runs (card FILES-SAFE, FILES-2). Rule: the number of
# running plugins is bounded, also when clients end their requests early.
DESCRIPTION="a running diff plugin holds no slot"
FILE="crates/ruum-core/src/versions/diff.rs"
PERL='s/let _slot = slot;/drop(slot);/'
TESTS="-p ruum-core --lib blobs::tests::a_diff_that_works_long_does_not_hold_the_runtime -- --exact"
PLACEHOLDER=0
