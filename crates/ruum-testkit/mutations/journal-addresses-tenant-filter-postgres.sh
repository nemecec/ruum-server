# Card ERASE-1. Security rule: every query filters by tenant_id (CLAUDE.md). The database user of the
# tests is a superuser, so row-level security does not hide the hole. Needs DATABASE_URL.
DESCRIPTION="the kept addresses of all spaces are readable by grant ID"
FILE="crates/ruum-core/src/journal/postgres.rs"
PERL='s/from journal_addresses where tenant_id = \$1 and/from journal_addresses where \$1::uuid is not null and/'
TESTS="-p ruum-core --lib journal::conformance::postgres_journal_conforms -- --exact"
PLACEHOLDER=0
