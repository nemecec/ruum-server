# Card PRIV-1 (PV-7). Security rule: a log answer never shows the pairwise subject of the person
# an app called for, also not from a row of an earlier release.
DESCRIPTION="searchAppLogs shows the pairwise subject of a delegated call"
FILE="crates/ruum-core/src/telemetry/query.rs"
PERL='s/if a\.key == super::ATTR_ON_BEHALF_OF \{/if false \&\& a.key == super::ATTR_ON_BEHALF_OF {/'
TESTS="-p ruum-core --lib telemetry::tests::an_app_call_record_joins_no_person_to_a_pseudonym -- --exact"
PLACEHOLDER=0
