# The memory store begins rebuilds of lost images without the tenant's bound (card APP-HEAL): a
# visitor who reloads an app with a lost image could make the platform build again and again.
DESCRIPTION="rebuilds of lost images are not bounded per tenant (memory store)"
FILE="crates/ruum-core/src/apps/store/memory.rs"
PERL='s/if count >= limit\.min\(bound\.max\) \{/if false \&\& count >= limit.min(bound.max) {/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::memory_store_conforms -- --exact"
PLACEHOLDER=0
