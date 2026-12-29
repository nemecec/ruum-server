# A tenant may write rows of another tenant (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a tenant may write rows of another tenant"
FILE="migrations/0101_app_events.sql"
PERL='s/with check \(tenant_id \= ruum_current_tenant\(\) or ruum_is_system\(\)\)\x27\, t\)\;/with check (true)\x27, t);/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_row_level_security_holds_each_table -- --exact"
PLACEHOLDER=0
