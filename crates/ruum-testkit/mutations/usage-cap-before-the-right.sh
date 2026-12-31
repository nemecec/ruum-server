# The answer of a cap comes before the check of the right (card PROVSAFE).
DESCRIPTION="anybody learns that a space is over its cap"
FILE="crates/ruum-api/src/routes/apps/deployments.rs"
PERL='s/state\.services\.apps\.require_deployer\(ctx, app\)\.await\?;/let _ = app;/'
TESTS="-p ruum-api --lib internal::tests::upstream_route::a_usage_cap_stops_deployments -- --exact"
PLACEHOLDER=0
