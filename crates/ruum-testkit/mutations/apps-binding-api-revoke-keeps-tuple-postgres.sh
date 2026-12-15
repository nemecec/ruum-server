# A revoked API binding keeps its `app_api_scope#consumer` tuple in the Postgres store (card
# B-3b). Security rule: after the revoke, the app principal cannot `call` the scope (an engine
# check, not the row).
DESCRIPTION="Postgres API binding revoke does not delete its consumer tuple"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/(\.bind\(scope\)\n\s*\.fetch_one\(&mut \*tx\)\n\s*\.await\?;\n\s*)if !kept && seen\.insert\(t\.clone\(\)\) \{/${1}if false \&\& !kept \&\& seen.insert(t.clone()) {/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_filters_by_tenant_without_rls -- --exact"
PLACEHOLDER=0
