# The same on Postgres (card MAIL-1, AUTH-3). Needs DATABASE_URL.
DESCRIPTION="the Postgres store ends no invitation of a removed admin"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/and coalesce\(created_obo, created_by\) = \$2 and accepted_at is null/and coalesce(created_obo, created_by) = \$2 and accepted_at is not null/'
TESTS="-p ruum-core --lib tenants::tests::postgres_impl::a_removed_or_demoted_admin_leaves_no_open_invitation -- --exact"
PLACEHOLDER=0
