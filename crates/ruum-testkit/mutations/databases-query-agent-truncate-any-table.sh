# The engine empties every table that an agent names, as the owner (card A2W).
# Security rule: no code of the tenant runs with the rights of the owner, and no table outside the
# list changes.
DESCRIPTION="truncate_tables does not check the tables under the lock"
FILE="crates/ruum-dbengine/src/postgres/truncate.rs"
PERL='s/if !r\.get::<bool, _>\("plain"\) \{/if false {/'
TESTS="-p ruum-dbengine --lib postgres::tests::truncate::only_plain_tables_are_emptied -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
