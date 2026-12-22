# The egress proxy forgets a usage batch when it answers (card I-8; Kimi review of I-8, finding
# 5). Rule: a batch comes again until the core confirms that it is stored.
DESCRIPTION="an unconfirmed batch of egress counts is dropped"
FILE="crates/ruum-egress/src/usage.rs"
PERL='s/g\.pending = \(!empty\)\.then\(\|\| batch\.clone\(\)\);/let _ = empty;/'
TESTS="-p ruum-egress --lib usage::tests::a_batch_comes_again_until_it_is_confirmed -- --exact"
PLACEHOLDER=0
