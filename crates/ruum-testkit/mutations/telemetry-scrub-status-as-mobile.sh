# Card PRIV-2 (Kimi's last review): the status and the size of an access log are not a mobile number.
DESCRIPTION="the status of an access log is not looked at"
FILE="crates/ruum-core/src/telemetry/scrub.rs"
PERL='s/ && !access_log_status\(b, i\)//'
TESTS="-p ruum-core --lib telemetry::tests::priv2::numbers_that_are_no_person_stay -- --exact"
PLACEHOLDER=0
