# A person who left the space causes no event (card R-6b3).
DESCRIPTION="a token of a removed person still publishes events for that person"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/if self\.s\.tenants\.role_of\(c\.tenant_id, person\)\.await\?\.is_none\(\) \{\n(\s+)return Ok\(EventAnswer::Gone\)/if false {\n$1return Ok(EventAnswer::Gone)/'
TESTS="-p ruum-runtime-api --test t6_world events::a_delegated_token_names_the_person"
PLACEHOLDER=0
