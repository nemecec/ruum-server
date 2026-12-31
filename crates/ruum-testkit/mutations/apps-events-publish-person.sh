# The person of an event comes from the verified token, not from the body (card R-6b3).
DESCRIPTION="the core takes the person of an event from the body"
FILE="crates/ruum-api/src/internal.rs"
PERL='s/q\.caller = c;\n\s+q\.delegation = d;\n(\s+)match s\.publish_event/q.caller = c;\n$1let _ = d;\n$1match s.publish_event/'
TESTS="-p ruum-runtime-api --test t6_world events::the_core_takes_the_publisher_only_from_the_token"
PLACEHOLDER=0
