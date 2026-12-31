# createAppDeployment does not ask the usage caps (card I-8): a stopped space starts previews.
DESCRIPTION="a new preview starts over the usage cap"
FILE="crates/ruum-api/src/routes/apps/deployments.rs"
PERL='s/check_cap\(&state, &ctx, id, Environment::Preview\)\.await\?;/let _ = Environment::Preview;/'
TESTS="-p ruum-api --lib internal::tests::upstream_route::a_usage_cap_stops_deployments -- --exact"
PLACEHOLDER=0
