# A refused path that answered late makes every later round of the wait for the network policies at
# least as long as that answer took (card SBX-3, Kimi round 4). Security rule: no code of an app runs
# before its network policies hold.
DESCRIPTION="a late answer to a round that did not hold is forgotten"
FILE="crates/ruum-runtime/supervisor/src/policies.rs"
PERL='s/self\.slowest\.max\(a\.took\)/self.slowest.min(a.took)/g'
TESTS="-p ruum-supervisor --lib a_late_answer_counts_after_a_round_that_did_not_hold"
PLACEHOLDER=0
