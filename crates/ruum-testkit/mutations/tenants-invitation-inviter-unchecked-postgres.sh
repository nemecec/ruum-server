# An invitation that was committed during the removal of its inviter still works (card MAIL-1,
# AUTH-3, the second guard). Needs DATABASE_URL.
DESCRIPTION="accept_invitation does not look at the inviter"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/if !rules::may_invite\(inviter\) \{/if !rules::may_invite(inviter.or(Some(MemberRole::Admin))) {/'
TESTS="-p ruum-core --lib tenants::tests::postgres_an_invitation_needs_an_inviter_who_may_invite -- --exact"
PLACEHOLDER=0
