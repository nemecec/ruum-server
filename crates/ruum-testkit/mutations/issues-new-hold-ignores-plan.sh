# A new report holds and shows its encrypted copies for 30 days on every plan (CONSENT-1 next to
# PRIV-2, integration of run 45). Privacy rule: a report never promises copies that ended with the logs.
DESCRIPTION="a new report holds and shows its copies longer than the plan keeps the logs"
FILE="crates/ruum-core/src/issues/reports.rs"
PERL='s/let mut until = capped_hold_until\(created_at, Some\(created_at \+ holds_for\(plan\)\)\);/let _ = plan;\n        let mut until = capped_hold_until(created_at, None);/'
TESTS="-p ruum-core --lib issues::tests::a_new_report_shows_its_copies_no_longer_than_the_plan_keeps_them -- --exact"
PLACEHOLDER=0
