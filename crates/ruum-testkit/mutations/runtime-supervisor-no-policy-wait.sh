# The supervisor of a Kubernetes sandbox waits until the network policies hold for its pod before it
# asks for the launch data (card SBX-3). Security rule: no code of an app runs before its network
# policies hold.
DESCRIPTION="the supervisor starts an app without a wait for the network policies"
FILE="crates/ruum-runtime/supervisor/src/main.rs"
PERL='s/Ok\(w\) => opts\.policies = Some\(w\),/Ok(_) => opts.policies = None,/'
TESTS="-p ruum-supervisor --test policies the_binary_waits_on_kubernetes"
PLACEHOLDER=0
