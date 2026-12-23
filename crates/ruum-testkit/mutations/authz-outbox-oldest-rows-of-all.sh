# The outbox worker bounds the rows of all tenants together (RELIABILITY-4, card TREE-1): one stuck
# tenant fills the bound, and the retries of every other tenant, also of revocations, never run.
DESCRIPTION="the outbox worker takes the oldest rows of all tenants"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/let page = Mutex::new\(page\.into_iter\(\)\);/let page = Mutex::new(page.into_iter().take(1));/'
TESTS="-p ruum-core --lib authz::outbox::tests::a_stuck_tenant_never_blocks_another -- --exact"
PLACEHOLDER=0
