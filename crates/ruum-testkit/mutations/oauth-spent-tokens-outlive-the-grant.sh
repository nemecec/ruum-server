# The spent tokens of an ended grant stay (card IDEMP-1, Kimi review). Rule: a hash is kept only while its
# grant lives, also under a server of the previous release. Needs DATABASE_URL.
DESCRIPTION="the trigger at the end of a grant deletes nothing"
FILE="migrations/0077_oauth_spent_tokens.sql"
PERL='s/when \(old\.ended_at is null and/when (false and/'
TESTS="-p ruum-core --lib agents::tests::the_database_forgets_spent_refresh_tokens"
PLACEHOLDER=0
