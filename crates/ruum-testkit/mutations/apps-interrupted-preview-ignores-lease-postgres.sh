# The sweeper ends a preview whose runner still holds its lease (card PUBLISH-2, RELIABILITY-3),
# in the Postgres store.
DESCRIPTION="a leased preview counts as interrupted (Postgres store)"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/and \(run_lease_until < now\(\)/and (run_lease_until is not null/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_conforms -- --exact"
PLACEHOLDER=0
