# The room for an event that is recorded later is only checked, not kept (card TELE-KEEP).
# Rule: an accepted event is recorded, and the limits of the buffer hold for it.
DESCRIPTION="the buffer gives away the room of an accepted event"
FILE="crates/ruum-core/src/usage/buffer.rs"
PERL='s/if !self\.lock\(\)\.quota\.take\(event\.tenant, rows\) \{\n            return Err\(no_room\(\)\);\n        \}/if !self.lock().quota.take(event.tenant, rows) {\n            return Err(no_room());\n        }\n        self.lock().quota.give_back(event.tenant, rows);\n        let rows = 0;/'
TESTS="-p ruum-core --lib usage::store_tests::held_room_is_kept_until_the_commit -- --exact"
PLACEHOLDER=0
