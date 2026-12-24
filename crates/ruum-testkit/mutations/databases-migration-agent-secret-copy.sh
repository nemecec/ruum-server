# An agent copies a secret column with a migration (card A2W, review).
# Security rule: a secret column never gets a place or a name without a class.
DESCRIPTION="a migration that copies a secret asks a person"
FILE="crates/ruum-core/src/databases/migrations.rs"
PERL='s/self\.check_agent_secrets\(&row, &req\.up\)\.await\?;//'
TESTS="-p ruum-core --lib databases::migrations::tests::an_agents_migration_never_moves_a_secret_on_postgres -- --exact"
PLACEHOLDER=0
