# The in-memory `createShareLink` does not check the membership under the limit lock (card
# PEOPLE; Kimi PEOPLE-4).
DESCRIPTION="an in-memory share link misses the removal of its maker"
FILE="crates/ruum-core/src/sharing/memory.rs"
PERL='s/&& self\.tenants\.role_of\(ctx\.tenant, u\)\.await\?\.is_none\(\)/&& false/'
TESTS="-p ruum-core --lib apps::roles::tests::memory_requests_wait_for_a_removal_and_old_addresses_decide_nothing -- --exact"
PLACEHOLDER=0
