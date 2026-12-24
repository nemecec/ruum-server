# All cache misses of the secret values wait in one queue (card TELE-KEEP, T-177).
# Rule: one app's slow secret load refuses no other tenant's batch.
DESCRIPTION="one slow secret load holds up every tenant"
FILE="crates/ruum-core/src/apps/secrets.rs"
PERL='s/REDACTION_LOADS: usize = 8/REDACTION_LOADS: usize = 1/'
TESTS="-p ruum-core --lib apps::secrets::tests::one_slow_app_secret_load_does_not_block_other_tenants"
PLACEHOLDER=0
