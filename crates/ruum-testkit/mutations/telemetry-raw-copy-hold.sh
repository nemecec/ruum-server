DESCRIPTION="the retention sweep ignores a visit hold"
FILE="crates/ruum-core/src/telemetry/raw_copy/day_keys.rs"
PERL='s/greatest\(expires_at,hold_until\)<=\$2/expires_at<=\$2/'
TESTS="-p ruum-core --lib telemetry::tests::raw::postgres_raw_copy_privacy -- --exact"
PLACEHOLDER=0
