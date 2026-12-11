# A report offers and attaches the browser records of another visitor of the same visit hash
# (card G-4). Security rule: design 9.7 "Only records of the reporter's own visit are offered;
# records about other people are never attached".
DESCRIPTION="a report reads browser records of other visitors"
FILE="crates/ruum-core/src/issues/app_reports.rs"
PERL='s/== Some\(reporter\.subject\.as_str\(\)\)/== Some(reporter.subject.as_str()) || true/'
TESTS="-p ruum-core --lib issues::tests::report_origin"
PLACEHOLDER=0
