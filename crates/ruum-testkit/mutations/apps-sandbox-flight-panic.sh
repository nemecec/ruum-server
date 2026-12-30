DESCRIPTION="the start of a sandbox that ends early stays in its slot"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/if !self\.landed \{/if false {/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::a_panicking_flight_clears_its_slot_so_the_next_request_wakes"
