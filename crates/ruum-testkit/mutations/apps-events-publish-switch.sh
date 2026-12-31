# The core publishes only with its switch of events on (card R-6b3).
DESCRIPTION="the core publishes with the switch of events off"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/if !apps\.events_enabled\(\) \{\n(\s+)return Ok\(EventAnswer::Off\)/if false {\n$1return Ok(EventAnswer::Off)/'
TESTS="-p ruum-runtime-api --test t6_world events::the_core_takes_the_publisher_only_from_the_token"
PLACEHOLDER=0
