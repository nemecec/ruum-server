# Card PRIV-2 (review T-5, PV-2, PV-9): a revealed value has the stand-in of its record.
DESCRIPTION="a revealed value is hashed as it is written"
FILE="crates/ruum-core/src/telemetry/issue_reveal.rs"
PERL='s/value: json,\n(\s+)pseudonym: classify::person_pseudonym\(p, value\),/pseudonym: p.pseudonym_of_canonical(json.as_str().unwrap_or_default()),\n$1value: json,/'
TESTS="-p ruum-core --lib issues::tests::report_origin::a_preview_report_never_shows_the_live_stand_in -- --exact"
PLACEHOLDER=0
