# Reuse of a refresh token is found only one rotation back (card IDEMP-1, AUTH-2; Postgres).
# Security rule: reuse of any old refresh token ends the grant. Needs DATABASE_URL.
DESCRIPTION="the Postgres OAuth server does not look at the spent tokens"
FILE="crates/ruum-core/src/agents/postgres.rs"
PERL='s/where s\.token_hash = \$1 and s\.tenant_id/where false and s.token_hash = \$1 and s.tenant_id/'
TESTS="-p ruum-core --lib agents::tests::postgres_impl::reuse_of_any_old_refresh_token_ends_the_grant -- --exact"
PLACEHOLDER=0
