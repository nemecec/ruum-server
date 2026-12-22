# The automatic rollback does not ask the usage caps (card I-8; Kimi review of I-8, finding 2): it
# starts a release in a space over its cap.
DESCRIPTION="the automatic rollback ignores a usage cap"
FILE="crates/ruum-core/src/apps/rollback.rs"
PERL='s/match services\.usage\.check_cap\(tenant, store::Environment::Live\) \{/match Ok::<(), Error>(()) {/'
TESTS="-p ruum-core --lib apps::rollback::tests::a_usage_cap_stops_an_automatic_rollback -- --exact"
PLACEHOLDER=0
