# Only the live deployment of the token's app publishes (card R-6b3).
DESCRIPTION="a replaced version still publishes events"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/let Some\(\(_, dep\)\) = self\.serving\(c\)\.await\? else \{\n(\s+)return Ok\(EventAnswer::Gone\);\n\s+\};/let Some(dep) = apps.store().get_deployment(c.tenant_id, c.app_id, c.deployment_id).await? else {\n$1return Ok(EventAnswer::Gone);\n        };/'
TESTS="-p ruum-runtime-api --test t6_world events::the_core_takes_the_publisher_only_from_the_token"
PLACEHOLDER=0
