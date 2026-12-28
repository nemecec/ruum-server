# The live plan checks agent migrations against current classes.
DESCRIPTION="The live plan checks agent migrations against current classes."
FILE="crates/ruum-core/src/apps/deployments/preview_migrations.rs"
PERL='s/\n    if ctx\.actor\.is_agent\(\) \{/\n    if ctx.actor.is_user() {/'
TESTS="-p ruum-core --lib live_publish_checks_secret_classes_in_memory"
PLACEHOLDER=0
