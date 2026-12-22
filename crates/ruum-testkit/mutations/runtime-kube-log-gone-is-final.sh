# A log follower stops at the first "not found" of its pod (card SANDBOX-2, backlog T-106). Rule: an
# early answer of the API server does not leave a run without its log.
DESCRIPTION="an early 404 ends the log of a run"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/Ok\(LogAnswer::Gone\) if misses < LOG_MISSES/Ok(LogAnswer::Gone) if misses > LOG_MISSES/'
TESTS="-p ruum-runtime --test kube a_log_that_is_not_found_at_first_is_still_followed"
PLACEHOLDER=0
