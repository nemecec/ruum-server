# A log record can stay a day longer than the plan's days (backlog T-323, card CONSENT-1). Rule: the
# paragraph for an app's privacy notice names the days, so no record is older.
DESCRIPTION="app logs stay longer than the privacy notice says"
FILE="crates/ruum-core/src/telemetry/retention.rs"
PERL='s/days\.saturating_sub\(1\)\.max\(1\)/days.max(1)/'
TESTS="-p ruum-core --lib telemetry::retention"
PLACEHOLDER=0
