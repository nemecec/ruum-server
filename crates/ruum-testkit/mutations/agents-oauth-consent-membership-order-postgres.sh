# Rule: OAuth consent verifies tenant membership before resolving the scope subtree root.
# Needs DATABASE_URL.
DESCRIPTION="the Postgres OAuth consent skips the initial membership check before checking the scope root"
FILE="crates/ruum-core/src/agents/postgres.rs"
PERL='s/if !member \{/if !member && false {/'
TESTS="-p ruum-core --lib agents::tests::postgres_impl::oauth_consent_checks_tenant_membership_before_scope_root -- --exact"
PLACEHOLDER=0
