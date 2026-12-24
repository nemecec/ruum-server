# An address with a blank in it counts as verified (card PEOPLE; Kimi PEOPLE-R3-2). Security rule:
# rights that wait for an address go to that address, never to a look-alike.
DESCRIPTION="a look-alike address with a blank is verified"
FILE="crates/ruum-core/src/identity/mod.rs"
PERL='s/login\.email_verified &= [^;]+;/let _ = odd;/'
TESTS="-p ruum-core --lib apps::roles::tests::memory_requests_wait_for_a_removal_and_old_addresses_decide_nothing -- --exact"
PLACEHOLDER=0
