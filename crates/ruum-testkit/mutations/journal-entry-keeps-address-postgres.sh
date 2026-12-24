# Card ERASE-1 (decision 0011-1). Privacy rule: a new journal entry names the grant, not the address.
# Needs DATABASE_URL.
DESCRIPTION="a new journal entry holds the address of the grantee (Postgres)"
FILE="crates/ruum-core/src/journal/postgres.rs"
PERL='s/super::take_address\(&mut entry\.data\)/super::take_address(\&mut entry.data.clone())/'
TESTS="-p ruum-core --lib journal::conformance::postgres_journal_conforms -- --exact"
PLACEHOLDER=0
