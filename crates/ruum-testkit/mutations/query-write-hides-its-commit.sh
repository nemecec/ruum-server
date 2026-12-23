# A write of queryDatabase does not say that it is committed (card IDEMP-1, WEB-4). Rule: when the
# query log fails after the commit, a retry with the same key does not write a second time.
DESCRIPTION="queryDatabase sets no commit mark after a write"
FILE="crates/ruum-core/src/databases/query/mod.rs"
PERL='s/if engine_mode == StatementMode::Write \{/if false {/'
TESTS="-p ruum-core --lib databases::query::tests::a_failure_after_the_commit_marks_the_write -- --exact"
PLACEHOLDER=0
