# The turn of a tenant has no end (Kimi, TREE1-RELIABILITY-1). Security rule: the revocations of one
# tenant do not wait for all rows of another.
DESCRIPTION="one tenant keeps the outbox worker"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/self\.started\.elapsed\(\) >= self\.time\n/self.started.elapsed() > Duration::MAX\n/'
TESTS="-p ruum-core --lib authz::outbox::tests::a_long_turn_ends_for_the_next_tenant -- --exact"
PLACEHOLDER=0
