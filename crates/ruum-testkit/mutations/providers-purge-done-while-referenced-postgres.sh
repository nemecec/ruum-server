# Postgres ends a purge while something refers to the node (card PROVSAFE).
DESCRIPTION="a purge that did not finish is done"
FILE="crates/ruum-core/src/providers/postgres.rs"
PERL='s/&& !finish_purge\(&mut tx, tenant, node\)\.await\?/\&\& !finish_purge(\&mut tx, tenant, node).await? \&\& false/'
TESTS="-p ruum-core --lib providers::store::tests::postgres_runs::a_purge_that_cannot_end_comes_again -- --exact"
PLACEHOLDER=0
