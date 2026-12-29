# The time of a removal does not cover an open invitation with a later date (card SMALL-49, backlog
# T-594). Security rule: an invitation of before a removal never lets the person in again.
DESCRIPTION="an invitation of before a removal, dated later, works in memory"
FILE="crates/ruum-core/src/tenants/memory.rs"
PERL='s/newest_open\.map_or\(now, \|open\| now\.max\(open\)\)/newest_open.map_or(now, |_| now)/'
TESTS="-p ruum-core --lib tenants::tests::memory_a_removal_covers_an_invitation_dated_later_and_allows_a_new_one -- --exact"
PLACEHOLDER=0
