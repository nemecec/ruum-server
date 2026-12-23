# Card ERASE-1. Security rule: every query filters by tenant_id (CLAUDE.md). The test turns
# forced row-level security off, so it does not hide the hole. Needs DATABASE_URL.
DESCRIPTION="the feed looks up the kept facts of every space"
FILE="crates/ruum-core/src/journal/postgres.rs"
PERL='s/from journal_anchors where tenant_id = \$1 and node_id = \$2 and seq < \$3/from journal_anchors where \$1::uuid is not null and node_id = \$2 and seq < \$3/'
TESTS="-p ruum-core --lib journal::conformance::postgres_kept_facts_and_addresses_filter_by_tenant -- --exact"
PLACEHOLDER=0
