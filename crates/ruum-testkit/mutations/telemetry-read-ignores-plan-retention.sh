# Telemetry reads ignore the days of the plan (card TELE-KEEP, T-323 and T-512).
# Rule: a record older than the plan's days cannot be read in any store.
DESCRIPTION="reads ignore the days of the plan"
FILE="crates/ruum-core/src/telemetry/retention.rs"
PERL='s/(pub fn readable_from.*\n    now - Duration::days\(i64::from\()AppPlanLimits::of\(plan\)\.telemetry_days\)\)/${1}AppPlanLimits::of(plan).telemetry_days.max(3650)))/'
TESTS="-p ruum-core --lib telemetry::query::tests::records_older_than_plan_days_cannot_be_read_in_memory"
PLACEHOLDER=0
