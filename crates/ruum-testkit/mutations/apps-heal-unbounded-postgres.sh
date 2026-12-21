# The Postgres store begins rebuilds of lost images without the tenant's bound (card APP-HEAL).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="rebuilds of lost images are not bounded per tenant (Postgres store)"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/if count >= limit\.min\(bound\.max\) \{/if false \&\& count >= limit.min(bound.max) {/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_conforms -- --exact"
PLACEHOLDER=0
