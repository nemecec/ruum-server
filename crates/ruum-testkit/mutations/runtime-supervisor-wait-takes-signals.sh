# The threads of the wait for the network policies never take a signal that the supervisor forwards
# to the app (card SBX-3, review). Rule: a stop soon after a start reaches the app.
DESCRIPTION="a SIGTERM soon after the start ends the supervisor and not the app"
FILE="crates/ruum-runtime/supervisor/src/policies.rs"
PERL='s/SigmaskHow::SIG_BLOCK/SigmaskHow::SIG_UNBLOCK/'
TESTS="-p ruum-supervisor --test wait_signals"
PLACEHOLDER=0
