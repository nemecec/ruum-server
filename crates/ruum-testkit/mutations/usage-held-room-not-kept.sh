# The room for an event that is recorded later is only checked, not kept (card TELE-KEEP).
# Rule: an accepted event is recorded, and the limits of the buffer hold for it.
DESCRIPTION="the buffer gives away the room of an accepted event"
FILE="crates/ruum-core/src/usage/buffer.rs"
PERL='s/let rows = if b\.quota\.take\(event\.tenant, most\) \{\n            most/let rows = if b.quota.take(event.tenant, most) {\n            b.quota.give_back(event.tenant, most);\n            0/'
TESTS="-p ruum-core --lib usage::store_tests::held_room_is_kept_until_the_commit -- --exact"
PLACEHOLDER=0
