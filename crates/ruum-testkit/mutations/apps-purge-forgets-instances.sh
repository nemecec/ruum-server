# A purge deletes the rows of an app while an instance may still run (card TRASHSTOP).
DESCRIPTION="a purge does not wait for a stop that failed"
FILE="crates/ruum-core/src/apps/stops.rs"
PERL='s/== Left::default\(\)/!= Left { in_slot: usize::MAX, ..Left::default() }/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::trash::a_purge_waits_until_everything_stopped::in_memory -- --exact"
PLACEHOLDER=0
