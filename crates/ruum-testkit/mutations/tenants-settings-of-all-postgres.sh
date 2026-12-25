# The settings of several tenants are read without the filter (card SMALL-48). The read has the system
# flag, so the filter is the only one.
# Security rule: a tenant that the caller did not name is never in the answer.
DESCRIPTION="settings_of_tenants gives the settings of every tenant"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/where tenant_id = any\(\$1\)"\n(\s*\)\)\)\n\s*\.bind\(&ids\))/where tenant_id = any(\$1) or true"\n$1/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_conforms -- --exact"
PLACEHOLDER=0
