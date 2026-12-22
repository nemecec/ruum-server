# Card PRIV-2 (review T-5, PV-2): an Estonian mobile number without +372 becomes a stand-in.
DESCRIPTION="national Estonian numbers are not looked for"
FILE="crates/ruum-core/src/telemetry/scrub.rs"
PERL='s/    estonian_mobiles\(b, &mut all\);\n//'
TESTS="-p ruum-core --lib telemetry::tests::priv2::encoded_and_national_values_are_found -- --exact"
PLACEHOLDER=0
