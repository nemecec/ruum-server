DESCRIPTION="the right to a large static file is not checked again"
FILE="crates/ruum-gateway/src/lib.rs"
PERL='s/static_files::stays_open\(&parts\.method, &resp\) \|\| late/late/'
TESTS="-p ruum-gateway --lib static_recheck_tests::a_large_file_ends_with_the_right"
