# A held app-to-app call asks the core again whose the called app's address is (card SBX-2, finding
# S-6). Security rule: when the called sandbox ended, its address may be another tenant's, which
# must not get the request's body and its Ruum-User.
DESCRIPTION="a held call connects to an old address without asking whose it is"
FILE="crates/ruum-runtime-api/src/internal.rs"
PERL='s/Some\(q\) if known\.elapsed\(\) >= ADDRESS_FRESH/Some(q) if known.elapsed() >= ADDRESS_FRESH * 1000/'
TESTS="-p ruum-runtime-api --test t6_world to_an_address_that_moved"
PLACEHOLDER=0
