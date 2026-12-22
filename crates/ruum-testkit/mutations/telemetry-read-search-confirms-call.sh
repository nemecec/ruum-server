# Card PRIV-1 (PV-7, Kimi finding 1). Security rule: a search by words does not confirm the call ID
# or the pairwise subject that the log answer hides.
DESCRIPTION="searchAppLogs finds a record by its hidden call ID"
FILE="crates/ruum-core/src/telemetry/mod.rs"
PERL='s/\.filter\(\|a\| query::is_searched\(a\)\)/.filter(|a| query::is_searched(a) || true)/'
TESTS="-p ruum-core --lib telemetry::tests::an_app_call_record_joins_no_person_to_a_pseudonym -- --exact"
PLACEHOLDER=0
