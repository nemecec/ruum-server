# Card CORE-3 (T-333) mutation: the in-memory store makes a member with too many agents a guest.
# Security rule: a guest never owns more live agents than the guest limit, also not one who was a
# member before.
CARD="CORE-3"
DESCRIPTION="the in-memory store lets a demoted member keep agents above the guest limit"
FILE="crates/ruum-core/src/tenants/memory.rs"
PERL='s/check_guest_agents\(plan, u32::try_from\(live\)\.unwrap_or\(u32::MAX\)\)\?;/let _ = check_guest_agents(plan, u32::try_from(live).unwrap_or(u32::MAX));/'
TESTS="-p ruum-core --lib agents::tests::memory_impl::a_member_with_too_many_agents_does_not_become_a_guest -- --exact"
PLACEHOLDER=0
