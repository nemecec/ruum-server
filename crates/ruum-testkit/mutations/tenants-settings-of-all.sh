# The memory store gives the settings of every tenant (card SMALL-48).
DESCRIPTION="settings_of_tenants gives the settings of every tenant (memory)"
FILE="crates/ruum-core/src/apps/store/memory.rs"
PERL='s/tenants\.iter\(\)\.filter_map\(\|t\| st\.tenants\.get\(t\)\)/st.tenants.values().filter(|_| !tenants.is_empty())/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::memory_store_conforms -- --exact"
PLACEHOLDER=0
