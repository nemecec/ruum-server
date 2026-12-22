# A replica that starts forgets the stored suspensions (card I-8; Kimi review of I-8, finding 3).
# Rule: while the usage cannot be read, a stopped space stays stopped.
DESCRIPTION="a replica that starts without the usage sums serves a suspended space"
FILE="crates/ruum-core/src/usage/service.rs"
PERL='s/levels\.insert\(s\.tenant, CapLevel::Suspended\);/let _ = (\&mut levels, s);/'
TESTS="-p ruum-core --lib usage::service_tests::in_memory::caps_stop_previews_first -- --exact"
PLACEHOLDER=0
