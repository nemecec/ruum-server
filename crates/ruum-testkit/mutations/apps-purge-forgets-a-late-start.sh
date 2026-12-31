# A purge counts a start before a release only until its record expired (card PROVSAFE).
DESCRIPTION="a purge does not wait for the lease of a start that did not pass"
FILE="crates/ruum-core/src/apps/store/memory.rs"
PERL='s/\*until \+ crate::apps::sandboxes::SLOT_LEASE > clock/*until > clock/'
TESTS="-p ruum-core --lib apps::store::"
PLACEHOLDER=0
