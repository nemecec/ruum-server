# A server error after a known commit gives the idempotency key up (card IDEMP-1, WEB-4).
# Rule: a retry never writes a second time when the server knows that the first write is there.
DESCRIPTION="the idempotency layer ignores the commit mark of a failed request"
FILE="crates/ruum-api/src/auth.rs"
PERL='s/end_failed\(&\*store, &key, commit\.is_set\(\), rparts/end_failed(&*store, &key, false, rparts/'
TESTS="-p ruum-api --lib auth::tests::a_failure_after_the_commit_keeps_the_key"
PLACEHOLDER=0
