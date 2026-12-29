# The in-memory binds take what waited before the person's last removal (card PEOPLE; Kimi
# PEOPLE-R3-1).
DESCRIPTION="a grant of before a removal binds in memory"
FILE="crates/ruum-core/src/tenants/memory.rs"
PERL='s/st\.left_at\.insert\(\(ctx\.tenant, user\), left\);//'
TESTS="-p ruum-core --lib apps::roles::tests::memory_requests_wait_for_a_removal_and_old_addresses_decide_nothing -- --exact"
PLACEHOLDER=0
