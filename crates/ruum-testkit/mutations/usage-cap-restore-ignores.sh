# restoreVersion of an app does not ask the usage caps (card I-8): a rollback goes live in a
# suspended space.
DESCRIPTION="a restore of an app runs over the usage cap"
FILE="crates/ruum-api/src/routes/versions.rs"
PERL='s/crate::routes::apps::deployments::check_cap\(&state, &ctx, node, live\)\.await\?;/let _ = live;/'
TESTS="-p ruum-api --lib internal::tests::upstream_route::a_usage_cap_stops_deployments -- --exact"
PLACEHOLDER=0
