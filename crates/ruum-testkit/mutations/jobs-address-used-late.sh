# The scheduler uses an address that the core gave before the process stood still (backlog T-471):
# the address may belong to another sandbox by then.
DESCRIPTION="a job is sent to an address from before a standstill"
FILE="crates/ruum-runtime-api/src/scheduler.rs"
PERL='s/if Instant::now\(\) >= connect_end \{/if false {/'
TESTS="-p ruum-runtime-api --test t6_world jobs::an_address_from_before_a_standstill_is_not_called -- --exact"
PLACEHOLDER=0
