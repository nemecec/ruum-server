# An event for a person is in the audit log (card R-6b3).
DESCRIPTION="an event for a person is not in the audit log"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/if e\.on_behalf_of\.is_some\(\) \{\n(\s+)let \(ctx, entry\) = audit_entry/if false {\n$1let (ctx, entry) = audit_entry/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::audit -- --exact"
PLACEHOLDER=0
