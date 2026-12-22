# The app gateway counts the age of a cached address from the core's answer (card SBX-2, finding
# S-6, Kimi rounds 3 and 4). Security rule: an address is the app's only while its sandbox runs.
DESCRIPTION="the age of a cached address counts from the end of its connection check"
FILE="crates/ruum-gateway/src/sandbox.rs"
PERL='s/self\.remember\(k, &u, answered\);/{ let _ = answered; self.remember(k, &u, Instant::now()); }/'
TESTS="-p ruum-gateway --lib a_cached_address_is_as_old_as_the_answer_of_the_core"
PLACEHOLDER=0
