# The app count of the plan leaves out copies whose app row is not written yet (card LIMITS-3,
# backlog T-319). Rule: a copied app counts from the commit of the copy, before the `copied`
# hook writes its row, so a create or a copy after it cannot pass the app count.
DESCRIPTION="the plan's app count reads only the app rows"
FILE="crates/ruum-core/src/apps/mod.rs"
PERL='s/Ok\(rows\.max\(nodes\)\)/{ let _ = nodes; Ok(rows) }/'
TESTS="-p ruum-core --lib nodes::copy_limits_tests::memory_impl::copies_count_against_the_plan -- --exact"
PLACEHOLDER=0
