# What an engine refuses slowly is tried in the same way each time (Kimi, TREE1-TURN-2). Security rule:
# one refused delete of a removal does not keep the delete of the membership for ever.
DESCRIPTION="a slow refusal keeps the other revocations of its stage"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/let half = stage\.len\(\) >> attempts\.clamp\(0, 30\);/let half = stage.len() >> attempts.clamp(0, 0);/'
TESTS="-p ruum-core --lib authz::outbox::tests::a_slow_refusal_never_keeps_the_rest_of_its_stage -- --exact"
PLACEHOLDER=0
