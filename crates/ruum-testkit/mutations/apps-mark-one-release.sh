# The mark gives up one release of a version, and an agent can still ask for another one of it (card
# IMAGE-LIFE).
DESCRIPTION="mark_versions_reclaimed marks only the releases it is given"
FILE="crates/ruum-core/src/apps/store/memory.rs"
PERL='s/if named\.contains\(&version\)/if ids.contains(&key.1)/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::memory_store_conforms -- --exact"
PLACEHOLDER=0
