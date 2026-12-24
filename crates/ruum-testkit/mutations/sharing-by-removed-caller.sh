# The in-memory `addGrant` and `createShareLink` do not look again, under the limit lock, whether
# the caller is in the tenant (card PEOPLE; Kimi PEOPLE-4 and PEOPLE-R2-1).
DESCRIPTION="an in-memory removed caller still shares"
FILE="crates/ruum-core/src/sharing/memory.rs"
PERL='s/if let Some\(u\) = ctx\.actor\.effective_user\(\)(\s+&& self\.tenants\.role_of)/if false && let Some(u) = ctx.actor.effective_user()$1/'
TESTS="-p ruum-core --lib apps::roles::tests::memory_requests_wait_for_a_removal_and_old_addresses_decide_nothing -- --exact"
PLACEHOLDER=0
