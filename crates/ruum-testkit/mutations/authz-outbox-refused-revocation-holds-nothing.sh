# A refused delete holds nothing (Kimi, TREE1-DELETE-HOLD-1). Security rule: the policy that the engine
# still has does not give `share` to a person who gets a higher role meanwhile.
DESCRIPTION="a refused revocation holds nothing"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/self\.revoked \|= Stage::of\(u\) == Stage::DeleteGranting;//'
TESTS="-p ruum-core --lib authz::outbox::tests::a_refused_revocation_holds_what_it_would_limit -- --exact"
PLACEHOLDER=0
