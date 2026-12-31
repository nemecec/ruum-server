# A version cursor may hold any time (card PROVSAFE).
DESCRIPTION="a bad cursor is a fault of the server"
FILE="crates/ruum-core/src/blobs/logic.rs"
PERL='s/\.filter\(\|at\| crate::paging::is_row_time\(\*at\)\)//'
TESTS="-p ruum-core --lib blobs::logic::tests::a_version_cursor_out_of_range_is_refused -- --exact"
PLACEHOLDER=0
