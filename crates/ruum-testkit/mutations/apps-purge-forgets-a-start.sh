# A purge does not wait for a start that is under way (card TRASHSTOP).
DESCRIPTION="a purge deletes the rows while an instance starts"
FILE="crates/ruum-core/src/apps/stops.rs"
PERL='s/usize::from\(s\.lease_live && \(s\.release_start \|\| s\.pending\.is_some\(\)\)\)/0/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::trash::a_purge_waits_for_a_start::in_memory -- --exact"
PLACEHOLDER=0
