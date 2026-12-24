# A rebuilt image counts as another version than the lost one, so one of the last 10 falls out (card
# IMAGE-LIFE).
DESCRIPTION="the images that a rebuild connects are different versions"
FILE="crates/ruum-core/src/apps/store/memory.rs"
PERL='s/if \*app == \(d\.tenant_id, d\.app_node_id\) &&/if false \&\& *app == (d.tenant_id, d.app_node_id) \&\&/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::memory_store_conforms -- --exact"
PLACEHOLDER=0
