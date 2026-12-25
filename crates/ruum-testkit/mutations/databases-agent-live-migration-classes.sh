# The locked live run checks agent migrations against current classes.
DESCRIPTION="The locked live run checks agent migrations against current classes."
FILE="crates/ruum-core/src/databases/migrations.rs"
PERL='s/self\.check_agent_secrets\(db, &run\.up\)\.await\?;/if run.approval.is_some() { self.check_agent_secrets(db, \&run.up).await?; }/'
TESTS="-p ruum-core --lib live_publish_checks_secret_classes_in_memory"
PLACEHOLDER=0
