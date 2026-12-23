# Where the allowed path connects late, a refused path gets as much more time to answer (card SBX-3,
# Kimi round 2). Security rule: no code of an app runs before its network policies hold, also on a
# slow node.
DESCRIPTION="a slow node's late answer counts as a network policy"
FILE="crates/ruum-runtime/supervisor/src/policies.rs"
PERL='s/QUIET\.max\(allowed_took \* QUIET_TIMES\)/QUIET.min(allowed_took * QUIET_TIMES + QUIET)/'
TESTS="-p ruum-supervisor --lib a_slow_node_gets_more_time"
PLACEHOLDER=0
