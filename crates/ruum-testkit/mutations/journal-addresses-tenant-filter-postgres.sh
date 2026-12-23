# Card ERASE-1. Security rule: every query filters by tenant_id (CLAUDE.md). The test turns
# forced row-level security off, so it does not hide the hole. Needs DATABASE_URL.
DESCRIPTION="the kept addresses of all spaces are readable by grant ID"
FILE="crates/ruum-core/src/journal/postgres.rs"
PERL='s/from journal_addresses where tenant_id = \$1 and/from journal_addresses where \$1::uuid is not null and/'
TESTS="-p ruum-core --lib journal::conformance::postgres_kept_facts_and_addresses_filter_by_tenant -- --exact"
PLACEHOLDER=0
