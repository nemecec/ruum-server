# The walk of a diff goes on below a path of any length (card FILES-SAFE, FILES-2). Rule: a path has a
# limit; what differs below it sets `truncated`.
DESCRIPTION="the path of a change has no limit"
FILE="crates/ruum-core/src/versions/plugins.rs"
PERL='s/const MAX_PATH: usize = 4 \* 1024;/const MAX_PATH: usize = usize::MAX;/'
TESTS="-p ruum-core --lib versions::plugins::tests::a_deep_document_makes_no_huge_result -- --exact"
PLACEHOLDER=0
