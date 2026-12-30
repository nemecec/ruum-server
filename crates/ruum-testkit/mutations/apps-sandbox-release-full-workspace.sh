# A full workspace does not end the drain (card LR-4).
DESCRIPTION="an app in a full workspace is down until the drain ends"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/full = matches!\(out, Flight::OverLimit\);/full = false \&\& matches!(out, Flight::OverLimit);/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::an_old_instance_makes_room_for_the_new_one::in_memory -- --exact"
PLACEHOLDER=0
