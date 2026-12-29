# A batch whose routing fails before any write is stored without issues (card SMALL-49, backlog
# T-589). Rule: it is refused and costs nothing (T-202), and the sender sends it again.
DESCRIPTION="a batch whose routing wrote nothing is stored and charged without its issues"
FILE="crates/ruum-core/src/telemetry/errors.rs"
PERL='s/Err\(e\) if !wrote => return Err\(e\)/Err(e) if !wrote \&\& stopped => return Err(e)/'
TESTS="-p ruum-core --lib issues::tests::monitoring::a_failed_routing_after_a_write_keeps_the_batch_in_memory -- --exact"
PLACEHOLDER=0
