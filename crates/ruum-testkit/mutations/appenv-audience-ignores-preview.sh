# A preview is told the live app's audience (card APP-ENV): it accepts the live visitors' tokens and
# refuses its own.
DESCRIPTION="a preview accepts the tokens of the live app"
FILE="crates/ruum-core/src/runtime/app_keys.rs"
PERL='s/Environment::Preview => AppEnv::Preview/Environment::Preview => AppEnv::Live/'
TESTS="-p ruum-core --lib runtime::app_keys"
PLACEHOLDER=0
