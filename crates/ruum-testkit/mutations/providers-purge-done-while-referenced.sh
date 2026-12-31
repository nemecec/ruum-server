# The memory store ends a purge while something refers to the node (card PROVSAFE).
DESCRIPTION="a purge that did not finish is done"
FILE="crates/ruum-core/src/providers/store.rs"
PERL='s/&& inner\.referenced\.contains\(&\(pending\.tenant_id, node\)\)/\&\& inner.referenced.contains(\&(pending.tenant_id, node)) \&\& false/'
TESTS="-p ruum-core --lib providers::store::tests::memory_runs::a_purge_that_cannot_end_comes_again -- --exact"
PLACEHOLDER=0
