# A sandbox start that made a pod but could not be recorded is tried again at every request (card
# SANDBOX-2, independent Kimi review finding 4). Rule: a store that fails does not make a storm of
# pods on the shared nodes.
DESCRIPTION="a start that cannot be recorded is tried again at every request"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/(independent Kimi review of SANDBOX-2, finding 4\)\.\n\s*)\(self\.note_failed_start\(&key\), None\)/$1(Flight::NotRunning, None)/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::a_start_that_cannot_be_recorded_is_not_tried_again_at_every_request -- --exact"
PLACEHOLDER=0
