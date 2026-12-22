# Card PRIV-2 (review T-5, PV-2): an Estonian personal code in free text becomes a stand-in.
DESCRIPTION="personal codes are not looked for"
FILE="crates/ruum-core/src/telemetry/scrub.rs"
PERL='s/    personal_codes\(b, &mut all\);\n//'
TESTS="-p ruum-core --lib telemetry::tests::priv2::encoded_and_national_values_are_found -- --exact"
PLACEHOLDER=0
