# A report holds the raw-copy day keys of every person of the visit, not only the reporter's
# (card G-4, Kimi review round 4, finding 2). Privacy rule: design 8.5 and decision 0005: a
# report keeps only the reporter's own values past normal retention.
DESCRIPTION="a report holds the raw-copy keys of every subject of the visit"
FILE="crates/ruum-core/src/telemetry/raw_copy/day_keys.rs"
PERL='s/&& \(s\.subject == subject \|\| \(until/\&\& (true || (until/'
TESTS="-p ruum-core --lib telemetry::raw_copy::tests::a_report_holds_only_the_reporters_keys -- --exact"
PLACEHOLDER=0
