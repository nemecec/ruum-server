# A batch is refused when its routing fails after it made an issue (card SMALL-49, backlog T-589).
# Rule: such a batch is stored and charged once; the sender does not send it again.
DESCRIPTION="a batch that made an issue is refused, and charged again when it comes again"
FILE="crates/ruum-core/src/telemetry/errors.rs"
PERL='s/Err\(e\) if !wrote => return Err\(e\)/Err(e) if !wrote || !stopped => return Err(e)/'
TESTS="-p ruum-core --lib issues::tests::monitoring::a_failed_routing_after_a_write_keeps_the_batch_in_memory -- --exact"
PLACEHOLDER=0
