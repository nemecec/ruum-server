# A removal that Postgres ends to break a deadlock with an accept of the previous release fails
# (card MAIL-1, Kimi finding 5). Needs DATABASE_URL.
DESCRIPTION="a change of members does not run again after a deadlock"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/if tries < 3 && d\.code/if tries < 1 \&\& d.code/'
TESTS="-p ruum-core --lib tenants::tests::postgres_an_accept_of_the_previous_release_does_not_fail_a_removal -- --exact"
PLACEHOLDER=0
