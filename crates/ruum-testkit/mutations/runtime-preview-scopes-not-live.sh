# A preview's app-to-app calls ignore the called app's live preview_scopes (Kimi review of B-3b,
# finding 2). Security rule (decision 0006-5): a preview gets only the called API's
# preview_scopes, and narrowing them takes effect for running previews.
DESCRIPTION="preview callers keep scopes that the called app removed from preview_scopes"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/\.filter\(\|s\| api\.preview_scopes\.iter\(\)\.any\(\|p\| p == s\)\)/.filter(|_| true)/'
TESTS="-p ruum-runtime-api --test t6_world narrowed_preview_scopes_stop_running_previews_at_once"
PLACEHOLDER=0
