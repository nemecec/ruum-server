# The internal gateway runs a call inside the caller's request handler (review of G-3c, required
# change 2). Rule: a caller that closes its connection mid-call still has its call recorded:
# the call runs to its end in a task of its own and writes its row.
DESCRIPTION="internal gateway drops a call and its row when the caller goes away"
FILE="crates/ruum-runtime-api/src/internal.rs"
PERL='s/tokio::spawn\(async move \{(\s*let _running = running;\s*)(finish_call\([^;]*?\)\.await)\s*\}\);/async move {$1Ok::<_, tokio::task::JoinError>($2) };/'
TESTS="-p ruum-runtime-api --test t6_world calls::a_caller_that_goes_away_mid_call_still_has_its_call_recorded -- --exact"
PLACEHOLDER=0
