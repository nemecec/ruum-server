# publishAppDeployment does not ask the usage caps (card I-8): a suspended space goes live.
DESCRIPTION="a publish runs over the usage cap"
FILE="crates/ruum-api/src/routes/apps/deployments.rs"
PERL='s/check_cap\(&state, &ctx, NodeId\(node\), Environment::Live\)\.await\?;/let _ = Environment::Live;/'
TESTS="-p ruum-api --lib internal::tests::upstream_route::a_usage_cap_stops_deployments -- --exact"
PLACEHOLDER=0
