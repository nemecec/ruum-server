# What was known before a fault of the store holds without an end (card TRASHSTOP).
DESCRIPTION="an app runs on without its record for any time"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/at\.elapsed\(\) < KNOWN_FOR/at.elapsed() < Duration::MAX/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::trash::a_running_app_outlives_a_blink_of_the_memory_store -- --exact"
PLACEHOLDER=0
