# The in-memory session binds what waits for an address that the person's provider no longer gives
# (card PEOPLE). Security rule: after a change at the provider, the old address can belong to
# somebody else.
DESCRIPTION="an in-memory session binds an address that the person no longer has"
FILE="crates/ruum-core/src/identity/memory.rs"
PERL='s/&& st\.identities\.iter\(\)\.any\(\|i\| \{/&& st.identities.iter().any(|i| {\n true ||/'
TESTS="-p ruum-core --lib apps::roles::tests::a_removal_ends_what_waits_and_only_the_same_address_binds -- --exact"
PLACEHOLDER=0
