# Card ERASE-1 (Kimi's independent review). Rule of decision 0002-6: who saw a node just before its
# trash learns of its purge, also when the retention deleted the entries before it.
DESCRIPTION="the retention forgets who had access before a trash"
FILE="crates/ruum-core/src/journal/anchors.rs"
PERL='s/        && keep\n/        \&\& keep \&\& false\n/'
TESTS="-p ruum-core --lib journal::feed::tests::a_purge_reaches_who_had_access_before_the_trash_after_the_retention -- --exact"
PLACEHOLDER=0
