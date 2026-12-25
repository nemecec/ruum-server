# The memory engine drops a database that was handed out as a half-made one (card DBCOPY).
CARD="DBCOPY"
DESCRIPTION="drop_unfinished of the memory engine ignores the mark"
FILE="crates/ruum-dbengine/src/memory/mod.rs"
PERL='s/is_some_and\(\|e\| e\.in_use\)/is_some_and(|e| false \&\& e.in_use)/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::a_job_drops_only_what_it_named -- --exact"
PLACEHOLDER=0
