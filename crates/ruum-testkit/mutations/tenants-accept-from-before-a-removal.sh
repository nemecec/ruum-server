# The in-memory acceptInvitation takes an invitation of before the person's last removal (card
# PEOPLE).
DESCRIPTION="an invitation of before a removal works in memory"
FILE="crates/ruum-core/src/tenants/memory.rs"
PERL='s/is_some_and\(\|left\| inv\.created_at <= \*left\)/is_some_and(|left| false \&\& inv.created_at <= *left)/'
TESTS="-p ruum-core --lib tenants::tests::memory_impl::an_open_invitation_does_not_bring_a_removed_person_back -- --exact"
PLACEHOLDER=0
