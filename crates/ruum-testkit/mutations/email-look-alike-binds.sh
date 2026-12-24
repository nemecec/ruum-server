# The in-memory stores compare addresses with the Unicode case rules (card PEOPLE). Security rule:
# rights that wait for an address go to that address, never to a look-alike.
DESCRIPTION="a look-alike address binds in memory"
FILE="crates/ruum-core/src/identity/mod.rs"
PERL='s/a\.trim\(\)\.eq_ignore_ascii_case\(b\.trim\(\)\)/a.trim().to_lowercase() == b.trim().to_lowercase()/'
TESTS="-p ruum-core --lib apps::roles::tests::a_removal_ends_what_waits_and_only_the_same_address_binds -- --exact"
PLACEHOLDER=0
