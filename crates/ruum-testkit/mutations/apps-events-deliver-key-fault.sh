# A fault of the key store counts as an unreadable event (review of card R-6c; section 18 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a fault of the key store counts as an unreadable event"
FILE="crates/ruum-core/src/apps/events/delivery.rs"
PERL='s/let keys = self\.s\.tenant_keys\.app_event_keys\(r\.tenant_id\)\.await\?;/let Ok(keys) = self.s.tenant_keys.app_event_keys(r.tenant_id).await else {\n            return no(NotCalled::Unreadable);\n        };/'
TESTS="-p ruum-core --lib apps::bindings::tests::deliveries::a_fault_of_ruum_burns_no_attempt -- --exact"
PLACEHOLDER=0
