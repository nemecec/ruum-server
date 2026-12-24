# The purge of an expired folder does not look at the items inside it that went to the trash before it
# (in-memory store; card FILES-SAFE, AUTHZ-5). Rule: an item that went to the trash on
# its own keeps its own trash period, also inside a folder that followed it.
DESCRIPTION="the in-memory purge takes an inner item before its time"
FILE="crates/ruum-core/src/nodes/memory.rs"
PERL='s/\.all\(\|r\| r\.trash_root != Some\(r\.node\.id\) \|\| r\.trash_is_over\(now, oldest\)\)/.all(|_| true)/'
TESTS="-p ruum-core --lib nodes::conformance::memory_stores_conform -- --exact"
PLACEHOLDER=0
