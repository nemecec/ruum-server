# One who only sees the app reads in the feed how many events failed (card R-6d1; section 19 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="one who only sees the app reads in the feed how many events failed"
FILE="crates/ruum-core/src/journal/feed.rs"
PERL='s/(\| EventType::AppEventsDiscarded\n\s*\) \{\n\s*)return Ok\(now && self\.access\.can_edit\(node\)\.await\?\);/$1return Ok(now);/'
TESTS="-p ruum-core --lib apps::bindings::tests::resend::the_content_is_nowhere_and_the_entry_names_the_person -- --exact"
PLACEHOLDER=0
