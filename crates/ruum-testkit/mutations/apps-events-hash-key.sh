# The idempotency key is hashed with a key that everybody knows (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the idempotency key is hashed with a key that everybody knows"
FILE="crates/ruum-core/src/privacy/keys.rs"
PERL='s/super\:\:hmac_sha256\(self\.hashing\.as_bytes\(\)\, \&msg\)/super::hmac_sha256(&[0; 32], &msg)/'
TESTS="-p ruum-core --lib privacy::keys::tests::memory_tenant_keys_conform -- --exact"
PLACEHOLDER=0
