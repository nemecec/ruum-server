# Card PRIV-2 (Kimi's last review): a quote before a mobile number is not an access log.
DESCRIPTION="any quote before a number counts as an access log"
FILE="crates/ruum-core/src/telemetry/scrub.rs"
PERL='s/&& !access_log_status\(b, i\)/&& !b[..i].ends_with(b"\\" ")/'
TESTS="-p ruum-core --lib telemetry::tests::priv2::encoded_and_national_values_are_found -- --exact"
PLACEHOLDER=0
