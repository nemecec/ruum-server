# A preview publishes nothing to live apps, whatever the runtime API sends (card R-6b3).
DESCRIPTION="the core publishes events of a preview"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/if c\.environment != AppEnv::Live \{\n(\s+)return Ok\(EventAnswer::Undeclared\)/if false {\n$1return Ok(EventAnswer::Undeclared)/'
TESTS="-p ruum-runtime-api --test t6_world events::the_core_takes_the_publisher_only_from_the_token"
PLACEHOLDER=0
