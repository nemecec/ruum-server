# The preview plan checks agent migrations against current classes.
DESCRIPTION="The preview plan checks agent migrations against current classes."
FILE="crates/ruum-core/src/apps/deployments/preview_migrations.rs"
PERL='s/let live = if ctx\.actor\.is_agent\(\) \{/let live = if ctx.actor.is_user() {/'
TESTS="-p ruum-core --lib live_publish_checks_secret_classes_in_memory"
PLACEHOLDER=0
