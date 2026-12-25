# The in-memory createInvitation counts the end of an invitation from its own date (card INV-ROLE).
# Rule: an invitation ends the usual days from now, also when a stored role change moves its date
# ahead of the clock.
DESCRIPTION="an invitation ends later when its date is ahead of the clock (memory)"
FILE="crates/ruum-core/src/tenants/memory.rs"
PERL='s/expires_at: now \+ time::Duration::days\(INVITATION_DAYS\)/expires_at: made + time::Duration::days(INVITATION_DAYS)/'
TESTS="-p ruum-core --lib tenants::tests::memory_a_role_lowering_covers_an_invitation_dated_later -- --exact"
PLACEHOLDER=0
