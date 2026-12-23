# Each changed block of a text diff gets a deadline of its own (card FILES-SAFE, FILES-2). Rule: one
# deadline holds for the whole diff, so hundreds of changed blocks do not add up to minutes.
DESCRIPTION="the word changes of each text block have their own deadline"
FILE="crates/ruum-core/src/versions/plugins.rs"
PERL='s/word_detail\(&o, &n, deadline\)/word_detail(\&o, \&n, Instant::now() + DIFF_DEADLINE)/'
TESTS="-p ruum-core --lib versions::plugins::tests::text_with_many_changed_blocks_ends_in_time -- --exact"
PLACEHOLDER=0
