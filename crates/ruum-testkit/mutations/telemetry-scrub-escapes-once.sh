# Card PRIV-2 (review T-5, PV-2): escapes encoded once more (%2540) are read too.
DESCRIPTION="only one level of percent escapes is decoded"
FILE="crates/ruum-core/src/telemetry/scrub.rs"
PERL='s/\.filter\(\|v\| has_escape\(&v\.text\)\)/.filter(|v| v.text.is_empty())/'
TESTS="-p ruum-core --lib telemetry::tests::priv2::encoded_and_national_values_are_found -- --exact"
PLACEHOLDER=0
