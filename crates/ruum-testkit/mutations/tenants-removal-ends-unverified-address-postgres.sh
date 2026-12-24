# The Postgres removeMember ends what waits for an address that nobody verified for the removed
# account (card PEOPLE). Security rule: an account that only claims an address decides nothing
# about the rights of its owner. Needs DATABASE_URL.
DESCRIPTION="the Postgres removeMember takes an unverified address for the person's"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/let email = address_now\(&mut tx, user\)\.await\?;/let email: Option<String> = sqlx::query_scalar("select email from users where id = \$1").bind(user).fetch_optional(&mut *tx).await?;/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_a_removal_leaves_what_waits_for_an_unverified_address -- --exact"
PLACEHOLDER=0
