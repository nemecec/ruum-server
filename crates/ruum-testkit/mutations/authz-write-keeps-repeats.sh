# One write names a relationship twice (card TREE-1, AUTHZ-1). SpiceDB refuses it, so a guest who
# copies a folder with two member links to one target could stop the revocations of the tenant.
DESCRIPTION="the engine write keeps repeated relationships"
FILE="crates/ruum-core/src/authz/batch.rs"
PERL='s/\.filter\(\|u\| seen\.insert\(u\.relationship\(\)\.clone\(\)\)\)/.filter(|u| { seen.insert(u.relationship().clone()); true })/'
TESTS="-p ruum-core --lib authz::conformance::memory_authz_conforms -- --exact"
PLACEHOLDER=0
