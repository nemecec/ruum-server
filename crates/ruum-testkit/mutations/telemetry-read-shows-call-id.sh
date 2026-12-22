# Card PRIV-1 (PV-7). Security rule: no log answer holds the call ID, which the audit record has
# next to the name of the person.
DESCRIPTION="searchAppLogs shows ruum.call"
FILE="crates/ruum-core/src/telemetry/query.rs"
PERL='s/\n    SHOWN_PLATFORM_FIELDS\n        \.contains\(&a\.key\.as_str\(\)\)\n/\n    (a.key != "ruum.later")\n/'
TESTS="-p ruum-core --lib telemetry::tests::an_app_call_record_joins_no_person_to_a_pseudonym -- --exact"
PLACEHOLDER=0
