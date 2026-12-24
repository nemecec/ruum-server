# Telemetry reads ignore the tenant's plan retention days (card TELE-KEEP, backlog T-323 / T-512).
# Security/privacy rule: a record older than the plan's days cannot be read in any store.
DESCRIPTION="telemetry reads ignore plan retention days"
FILE="crates/ruum-core/src/telemetry/retention.rs"
PERL='s/pub fn readable_from\(plan: Plan, now: OffsetDateTime\) -> OffsetDateTime \{\n    let days = AppPlanLimits::of\(plan\)\.telemetry_days;\n    now - Duration::days\(i64::from\(days\)\)/pub fn readable_from(_plan: Plan, now: OffsetDateTime) -> OffsetDateTime {\n    now - Duration::days(3650)/'
TESTS="-p ruum-core --lib telemetry::query::tests::records_older_than_plan_days_cannot_be_read_in_memory -- --exact"
PLACEHOLDER=0
