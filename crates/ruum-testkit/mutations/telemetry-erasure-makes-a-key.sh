# An erasure makes the key of a space that has none (card PROVSAFE).
DESCRIPTION="an erasure leaves a new key behind"
FILE="crates/ruum-core/src/telemetry/erasure.rs"
PERL='s/self\.keys\.existing_tenant_key\(tenant\)\.await\?/Some(self.keys.tenant_key(tenant).await?)/'
TESTS="-p ruum-core --lib telemetry::tests::raw::an_erasure_makes_no_key_in_memory -- --exact"
PLACEHOLDER=0
