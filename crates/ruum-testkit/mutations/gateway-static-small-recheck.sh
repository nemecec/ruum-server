DESCRIPTION="each small static file starts a recheck"
FILE="crates/ruum-gateway/src/lib.rs"
PERL='s/static_files::stays_open\(&parts\.method, &resp\) \|\| late/true/'
TESTS="-p ruum-gateway --lib static_recheck_tests::a_small_file_asks_nothing_and_a_large_one_is_whole"
