# Card PRIV-2 (review T-5, PV-2): the check digit bounds the false matches of the personal code.
DESCRIPTION="a personal code counts without its check digit"
FILE="crates/ruum-core/src/telemetry/scrub.rs"
PERL='s/check == d\[10\]/check <= 10/'
TESTS="-p ruum-core --lib telemetry::tests::priv2::personal_codes_need_a_date_and_the_check_digit -- --exact"
PLACEHOLDER=0
