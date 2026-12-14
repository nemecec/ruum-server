# A WebSocket recheck of an app_binding token counts against the caller's rate (card B-3b; review
# of B-3b, required change 2). Rule: an open connection's rechecks are the same call, so they
# neither use up the caller's rate nor write a telemetry row.
DESCRIPTION="app_binding rechecks count against the rate"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/if !recheck && let Some\(retry_after\)/if let Some(retry_after)/'
TESTS="-p ruum-gateway --test t6_world app_binding_checks_are_rate_limited -- --exact"
PLACEHOLDER=0
