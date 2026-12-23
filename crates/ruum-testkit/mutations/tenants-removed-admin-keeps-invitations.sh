# A removed or demoted admin keeps the invitations that they made, and comes back with one (card
# MAIL-1, AUTH-3).
DESCRIPTION="the invitations of a person who may no longer invite stay open"
FILE="crates/ruum-core/src/tenants/memory.rs"
PERL='s/r\.revoked_at = Some\(now\);\s+ended \+= 1;/ended += 1;/'
TESTS="-p ruum-core --lib tenants::tests::memory_impl::a_removed_or_demoted_admin_leaves_no_open_invitation -- --exact"
PLACEHOLDER=0
