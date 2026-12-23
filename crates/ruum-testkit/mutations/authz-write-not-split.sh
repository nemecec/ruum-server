# A long list of relationship updates goes to the engine in one request (card TREE-1, AUTHZ-1).
# Security rule: a revocation always reaches the engine. SpiceDB refuses more than 1,000 updates in
# one write, and the refused row held back every later permission change of the tenant.
DESCRIPTION="the engine write is not split into parts"
FILE="crates/ruum-core/src/authz/batch.rs"
PERL='s/parts_of\(updates, WRITE_PART\)/parts_of(updates, usize::MAX)/'
TESTS="-p ruum-core --lib authz::conformance::memory_authz_conforms -- --exact"
PLACEHOLDER=0
