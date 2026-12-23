# A refused step from one role to another keeps only the end of the old role (Kimi, TREE1-TURN-3).
# Security rule: the old role ends as soon as the engine takes it, also behind a hold.
DESCRIPTION="a refused step down keeps half of itself"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/last\.extend\(one\.updates\.iter\(\)\.cloned\(\)\);/last.extend(one.updates[1..].iter().cloned());/'
TESTS="-p ruum-core --lib authz::outbox::tests::a_step_down_in_two_tries_goes_behind_a_hold -- --exact"
PLACEHOLDER=0
