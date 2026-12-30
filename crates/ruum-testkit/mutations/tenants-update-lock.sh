# The Postgres tenant store reads and updates tenant settings without locking the tenant row.
# Security rule: `PgTenantStore::update` takes the tenant row lock (`hold::lock_for_count`) before
# reading `settings` so concurrent policy changes and `members_can_share` tuples stay serialized
# (tenants/postgres.rs).
DESCRIPTION="PgTenantStore::update omits hold::lock_for_count before reading tenant settings"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/hold::lock_for_count\(&mut tx, ctx\.tenant\)\.await\?;\s*(require_role\(role_in\(&mut tx, ctx\.tenant, user\)\.await\?, MemberRole::Admin\)\?;\s*let mut t = tenant_row\(&mut tx, ctx\.tenant\)\.await\?;)/$1/'
TESTS="-p ruum-core --lib tenants::tests::postgres_update_locks_the_tenant_row"
PLACEHOLDER=0
