# The tables have no forced row-level security (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the tables have no forced row-level security"
FILE="migrations/0101_app_events.sql"
PERL='s/execute format\(\x27alter table \%I force row level security\x27\, t\)\;/null;/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_row_level_security_holds_each_table -- --exact"
PLACEHOLDER=0
