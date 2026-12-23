# One caller can leave any number of writes behind (card IDEMP-1, WEB-4; Kimi review).
# Rule: the writes that go on after their client went away are limited per caller.
DESCRIPTION="the limit per caller of writes without a client is not checked"
FILE="crates/ruum-api/src/auth.rs"
PERL='s/own >= LEFT_WRITES_PER_CALLER \|\| //'
TESTS="-p ruum-api --lib auth::tests::a_caller_leaves_a_limited_number_of_writes_behind"
PLACEHOLDER=0
