# The internal gateway runs a call inside the caller's request handler (review of G-3c, required
# change 2). Rule: a caller that closes its connection mid-call still has its call recorded:
# the call runs to its end in a task of its own and writes its row.
DESCRIPTION="internal gateway drops a call and its row when the caller goes away"
FILE="crates/ruum-runtime-api/src/internal.rs"
PERL='s/tokio::spawn\(finish_call\(([^;]*?)\)\);/async { Ok::<_, tokio::task::JoinError>(finish_call($1).await) };/'
TESTS="-p ruum-runtime-api --test t6_world calls::a_caller_that_goes_away_mid_call_still_has_its_call_recorded -- --exact"
PLACEHOLDER=0
