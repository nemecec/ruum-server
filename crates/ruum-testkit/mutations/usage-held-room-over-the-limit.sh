# A full buffer still gives room to an event that is recorded later (card TELE-KEEP).
# Security rule: while the store does not answer, one tenant never fills the memory of the server.
DESCRIPTION="events with held room pass the limit of the usage buffer"
FILE="crates/ruum-core/src/usage/buffer.rs"
PERL='s/(let rows = 1 \+ usize::from\(event\.meter\.is_event\(\)\);\n        )if !self\.lock\(\)\.quota\.take\(event\.tenant, rows\) \{\n            return Err\(no_room\(\)\);\n        \}/${1}let rows = if self.lock().quota.take(event.tenant, rows) { rows } else { 0 };/'
TESTS="-p ruum-core --lib usage::store_tests::held_room_never_passes_the_limit -- --exact"
PLACEHOLDER=0
