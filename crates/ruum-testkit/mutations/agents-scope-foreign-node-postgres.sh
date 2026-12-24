# A user names a node of another tenant as the scope of an agent (Postgres store; card FILES-SAFE,
# AUTHZ-6: no foreign key refuses it since migration 0078). Rule: the scope root is a node of the tenant.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the Postgres store does not check that the scope root is in the tenant"
FILE="crates/ruum-core/src/identity/postgres.rs"
PERL='s/        if exists \{/        if exists || true {/'
TESTS="-p ruum-core --lib agents::tests::postgres_impl::a_scope_root_must_be_a_node_of_the_tenant -- --exact"
PLACEHOLDER=0
