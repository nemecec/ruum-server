# Card PRIV-2 (review T-5, PV-2): an e-mail has letters of any script.
DESCRIPTION="only ASCII letters count in an e-mail"
FILE="crates/ruum-core/src/telemetry/scrub.rs"
PERL='s/c\.is_alphanumeric\(\) \|\| is_combining_mark\(c\)/false/'
TESTS="-p ruum-core --lib telemetry::tests::priv2::encoded_and_national_values_are_found -- --exact"
PLACEHOLDER=0
