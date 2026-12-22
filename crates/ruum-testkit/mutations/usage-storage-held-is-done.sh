# A pass takes a day as measured while another process holds its claim (card I-8; Kimi review 3 of
# I-8, finding 1): when that process died, nobody measures the day.
DESCRIPTION="a held storage claim counts as a measured day"
FILE="crates/ruum-core/src/usage/service.rs"
PERL='s/StorageClaim::Held => return Ok\(false\)/StorageClaim::Held => return Ok(true)/'
TESTS="-p ruum-core --lib usage::service_tests::in_memory::a_dead_claim_is_taken_over -- --exact"
PLACEHOLDER=0
