# Card PRIV-2 (review T-5, PV-2; design 9.6): the free-text scrubber reads percent escapes, or mari%40acme.ee stays readable.
DESCRIPTION="percent escapes are not decoded before the patterns"
FILE="crates/ruum-core/src/telemetry/scrub.rs"
PERL='s/let one = has_escape\(text\)\.then/let one = false.then/'
TESTS="-p ruum-core --lib telemetry::tests::priv2::encoded_and_national_values_are_found -- --exact"
PLACEHOLDER=0
