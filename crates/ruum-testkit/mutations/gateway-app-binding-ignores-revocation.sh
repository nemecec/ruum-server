# Gateway app_binding verification skips the SpiceDB app_api_scope#call check (card B-3b).
# Security rule: every external app-to-app call must pass both the active binding row and the
# SpiceDB app_api_scope#call tuple check.
DESCRIPTION="gateway app_binding skips SpiceDB app_api_scope#call check"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/&super::bindings::api_scope_object\(target_app, &bt\.api, scope\),\n(\s*)None,\n(\s*)\)\n(\s*)\.await\?\n(\s*)\{\n(\s*)return Ok\(AppBindingAnswer::Forbidden\);/&super::bindings::api_scope_object(target_app, &bt.api, scope),\n${1}None,\n${2})\n${3}.await?\n${4}{\n${5}let _ = AppBindingAnswer::Forbidden;/'
TESTS="-p ruum-gateway --test t6_world app_binding_token_calls_external_api_and_enforces_revocation_expiry_and_isolation -- --exact"
PLACEHOLDER=0
