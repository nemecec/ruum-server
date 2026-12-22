# A refusal after the time of a turn is no refusal (Kimi, TREE1-TURN-1). Security rule: a row that
# the engine refuses slowly does not hold the later revocations back for ever.
DESCRIPTION="a slow refusal is not recorded"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/if over \&\& sent\.refusal\.is_none\(\)/if over/'
TESTS="-p ruum-core --lib authz::outbox::tests::a_slow_refusal_is_recorded_and_holds_nothing_back -- --exact"
PLACEHOLDER=0
