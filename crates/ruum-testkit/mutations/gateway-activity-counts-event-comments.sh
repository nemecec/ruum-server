# The heartbeats of server-sent events count as data (card LR-2).
DESCRIPTION="comments of an event stream keep an app awake"
FILE="crates/ruum-gateway/src/activity.rs"
PERL='s/\(Line::Start, b.:.\) => Line::Comment/(Line::Start, b\x27:\x27) => Line::Field/'
TESTS="-p ruum-gateway --test open_activity"
PLACEHOLDER=0
