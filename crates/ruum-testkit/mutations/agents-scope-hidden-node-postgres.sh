# A user names a folder that they cannot see as the scope of an agent (Postgres store; card FILES-SAFE,
# AUTHZ-6). Rule: a hidden node gives the same 404 as an unknown ID.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the Postgres stores do not check view on the scope root"
FILE="crates/ruum-core/src/identity/postgres.rs"
PERL='s/if exists && scope_root_visible\(self\.authz\.as_deref\(\), ctx, node\)\.await\? \{/if exists {/'
TESTS="-p ruum-core --lib agents::tests::postgres_a_scope_root_must_be_visible -- --exact"
PLACEHOLDER=0
