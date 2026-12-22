# Card PRIV-2 (review T-5, PV-9; decision 0006-8, P-107): a value revealed from a preview report shows the stand-in of the preview, never the live one.
DESCRIPTION="a revealed value is hashed with the live key"
FILE="crates/ruum-core/src/telemetry/issue_reveal.rs"
PERL='s/source_telemetry_key\(&key, &source\)/super::app_telemetry_key(\&key, source.app)/'
TESTS="-p ruum-core --lib issues::tests::report_origin::a_preview_report_never_shows_the_live_stand_in -- --exact"
PLACEHOLDER=0
