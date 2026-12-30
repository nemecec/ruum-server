# The cursor of the retired slots is a filter in a generic plan (card LR-4).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="a late page of the retired slots reads all slots before it"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/and \(s\.tenant_id, s\.deployment_id\) > \(\$3, \$4\) /and (\$3::uuid is null or (s.tenant_id, s.deployment_id) > (\$3, \$4)) /'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_retired_sandbox_slots_uses_its_partial_index -- --exact"
PLACEHOLDER=0
