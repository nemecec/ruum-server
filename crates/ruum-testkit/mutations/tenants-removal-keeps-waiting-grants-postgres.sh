# The Postgres removeMember leaves the grants that wait for the person's verified address (card
# PEOPLE). Security rule: such a grant on a node in the trash must not let the person in again
# after a restore. Needs DATABASE_URL.
DESCRIPTION="the Postgres removeMember keeps what waits for the address"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/("select trim\(u\.email\) from users u where u\.id = \$1 and ",\s*)holds_address!\("u"\)/$1"false"/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_a_removal_ends_what_waits_for_the_address -- --exact"
PLACEHOLDER=0
