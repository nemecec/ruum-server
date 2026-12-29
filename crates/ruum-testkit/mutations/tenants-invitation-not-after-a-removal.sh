# The in-memory createInvitation does not look at the removals (card SMALL-49, backlog T-594). Rule: an
# invitation that an admin sends after a removal is always a new one, also when the time of the
# removal is ahead of the clock.
DESCRIPTION="a new invitation can have a time before a stored removal (memory)"
FILE="crates/ruum-core/src/tenants/memory.rs"
PERL='s/lowered\.max\(removed\)/lowered.max(removed.filter(|_| false))/'
TESTS="-p ruum-core --lib tenants::tests::memory_a_removal_covers_an_invitation_dated_later_and_allows_a_new_one -- --exact"
PLACEHOLDER=0
