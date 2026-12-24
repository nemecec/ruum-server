# The in-memory stores take a verified address of the past for the address of the person (card
# PEOPLE; Kimi PEOPLE-2 and PEOPLE-3).
DESCRIPTION="an in-memory address of the past still decides about rights"
FILE="crates/ruum-core/src/identity/memory.rs"
PERL='s/&& self\.identities\.iter\(\)\.any\(\|i\| \{/&& self.identities.iter().any(|i| {\n true ||/'
TESTS="-p ruum-core --lib apps::roles::tests::memory_requests_wait_for_a_removal_and_old_addresses_decide_nothing -- --exact"
PLACEHOLDER=0
