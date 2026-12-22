# The waiting usage has no reserved room (card I-8; Kimi review of I-8, finding 6). Rule: one
# tenant never stops the metering or the telemetry of another.
DESCRIPTION="a full usage buffer refuses every tenant"
FILE="crates/ruum-core/src/usage/quota.rs"
PERL='s/ \&\& mine > self\.room\.reserved//'
TESTS="-p ruum-core --lib usage::store_tests::a_tenant_fills_only_its_share -- --exact"
PLACEHOLDER=0
