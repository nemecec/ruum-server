# An answer of a refused path that comes after the wait still counts before the app starts (card
# SBX-3, Kimi round 1). Security rule: no code of an app runs before its network policies hold, also
# on a node that answers slowly.
DESCRIPTION="a late answer of a refused path does not stop the start"
FILE="crates/ruum-runtime/supervisor/src/policies.rs"
PERL='s/while self\.late\.try_recv\(\)\.is_ok\(\)/while self.late.try_recv().is_ok() \&\& false/'
TESTS="-p ruum-supervisor --lib a_slow_answer_counts"
PLACEHOLDER=0
