# The in-memory `addAppRoleGrant` does not look again whether the caller is in the tenant (card
# PEOPLE; Kimi PEOPLE-R2-1).
DESCRIPTION="a removed caller still gives an app role in memory"
FILE="crates/ruum-core/src/apps/roles/memory.rs"
PERL='s/&& tenants\.role_of\(ctx\.tenant, u\)\.await\?\.is_none\(\)/&& false/'
TESTS="-p ruum-core --lib apps::roles::tests::memory_requests_wait_for_a_removal_and_old_addresses_decide_nothing -- --exact"
PLACEHOLDER=0
