# The Postgres retired sandbox slots query wraps the keyset cursor in `$1::uuid is null or ...`,
# turning the cursor from an index bound into a post-index filter in a generic plan (card LR-4).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres retired sandbox slots query loses its cursor index bound in a generic plan"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/and \(s\.tenant_id, s\.deployment_id, s\.environment\) > \(\$1, \$2, \$3::text::app_environment\)/and (\$1::uuid is null or (s.tenant_id, s.deployment_id, s.environment) > (\$1, \$2, \$3::text::app_environment))/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_retired_sandbox_slots_uses_its_partial_index -- --exact"
PLACEHOLDER=0
