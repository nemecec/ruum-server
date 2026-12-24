# A rebuild moves only its own release to the new image, so one version counts as two and one of the
# last 10 falls out (card IMAGE-LIFE).
DESCRIPTION="a rebuilt image moves one release of its version only"
FILE="crates/ruum-core/src/apps/store/memory.rs"
PERL='s/ids\.sort\(\);\n(\s*ids\.into_iter\(\))/ids.retain(|d| *d == heal.deployment_id);\n$1/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::memory_store_conforms -- --exact"
PLACEHOLDER=0
