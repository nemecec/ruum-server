# The sweep ends the record of a start that may still be under way (card PROVSAFE).
DESCRIPTION="a late instance of a start before a release has no record"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/&& s\.until \+ self\.lease <= now/\&\& s.until <= now/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::trash::the_sweep_ends_what_a_lost_start_before_a_release_left::in_memory -- --exact"
PLACEHOLDER=0
