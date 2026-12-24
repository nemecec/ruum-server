# A server that lost the lease of a sweep goes on with it (card IMAGE-LIFE, backlog T-303).
DESCRIPTION="a sweep goes on after its lease went to another server"
FILE="crates/ruum-core/src/apps/sweep_lease.rs"
PERL='s/Ok\(Ok\(true\)\) => ends = asked \+ lease,/Ok(Ok(_)) => ends = asked + lease,/'
TESTS="-p ruum-core --lib apps::lifecycle_tests::a_long_sweep_keeps_its_lease_and_a_late_holder_stops -- --exact"
PLACEHOLDER=0
