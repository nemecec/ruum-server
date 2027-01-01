# The end of the wait for the space is an answer that one can repeat (card ALWAYSON2).
DESCRIPTION="the end of the wait for the space is an internal error"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/Some\("55P03"\) => \{\n\s+crate::apps::limits::space_busy/Some("xxxxx") => {\n            crate::apps::limits::space_busy/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_a_counted_release_waits_shortly_and_first_for_the_space -- --exact"
PLACEHOLDER=0
