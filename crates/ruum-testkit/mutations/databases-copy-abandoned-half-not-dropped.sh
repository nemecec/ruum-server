# Recovery skips dropping unregistered abandoned half copies before retrying a copy job
# (card DB-COPY). Security rule: an abandoned half copy is dropped, never given out.
DESCRIPTION="copy job recovery skips dropping unregistered abandoned half copies"
FILE="crates/ruum-core/src/databases/provider.rs"
PERL='s/if self\.deps\.store\.get\(tenant, target\)\.await\?\.is_none\(\) \{/if false && self.deps.store.get(tenant, target).await?.is_none() {/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::copy_survives_kill_at_every_step -- --exact"
PLACEHOLDER=0
