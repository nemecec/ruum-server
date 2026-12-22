# Card PRIV-2 (review T-5, PV-3; design 9.6): a browser route that nobody classified counts as personal.
DESCRIPTION="an unclassified browser route stays readable"
FILE="crates/ruum-core/src/telemetry/browser.rs"
PERL='s/FieldClass::Personal => by_segment\(path, host, matcher, pseudonymizer, report\),/FieldClass::Personal => path.clone(),/'
TESTS="-p ruum-core --lib telemetry::tests::priv2::an_unclassified_browser_route_is_personal -- --exact"
PLACEHOLDER=0
