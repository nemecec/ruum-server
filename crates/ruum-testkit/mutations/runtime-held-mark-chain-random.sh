# The next mark of a held call's chain has a random nonce (card LIMITS-3, backlog T-312; Kimi
# review of LIMITS-3, round 3, finding 2). Security rule: a chain is one fixed list of marks,
# the same on every replica, so each replica takes each mark once and one counted check gives
# at most MAX_HELD_QUESTIONS uncounted questions per replica (a random next nonce would let a
# mark taken on several replicas branch into several chains).
DESCRIPTION="the next held-call mark of a chain has a random nonce"
FILE="crates/ruum-core/src/apps/call_rates/held.rs"
PERL='s/next_nonce\(key, &taken\.nonce\),/{ let _ = next_nonce; rand::random() },/'
TESTS="-p ruum-core --lib apps::call_rates::held::tests::a_chain_goes_on_across_replicas_and_is_bounded_per_replica -- --exact"
PLACEHOLDER=0
