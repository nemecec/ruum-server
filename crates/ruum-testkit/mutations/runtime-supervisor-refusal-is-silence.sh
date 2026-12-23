# An error of a path that the network policies refuse is an answer, not silence: the policies drop
# packets, so an error says that they do not hold yet (card SBX-3). Security rule: no code
# of an app runs before its network policies hold.
DESCRIPTION="a refused connection counts as a network policy"
FILE="crates/ruum-runtime/supervisor/src/policies.rs"
PERL='s/e\.kind\(\) != ErrorKind::TimedOut/e.kind() == ErrorKind::Other/'
TESTS="-p ruum-supervisor --test policies one_answer_of_a_refused_path_stops_the_start"
PLACEHOLDER=0
