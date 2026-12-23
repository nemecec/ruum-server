# The activity route takes a report from anybody on the internal listener (card LR-2).
DESCRIPTION="the activity route needs no credential"
FILE="crates/ruum-api/src/internal.rs"
PERL='s/(async fn activity\(.*?)if !report_caller\(&s, &headers\)/$1if false \&\& !report_caller(\&s, \&headers)/s'
TESTS="-p ruum-api --lib internal::tests::upstream_route::the_activity_route_keeps_a_running_app_awake -- --exact"
PLACEHOLDER=0
