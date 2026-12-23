# The rotations of a server of the previous release leave no spent token (card IDEMP-1, AUTH-2; Kimi
# review). Security rule: reuse of any old refresh token ends the grant. Needs DATABASE_URL.
DESCRIPTION="the trigger of the spent refresh tokens keeps nothing"
FILE="migrations/0074_oauth_spent_tokens.sql"
PERL='s/when \(old\.refresh_token_hash is not null/when (false/'
TESTS="-p ruum-core --lib agents::tests::reuse_after_rotations_of_the_previous_release_ends_the_grant -- --exact"
PLACEHOLDER=0
