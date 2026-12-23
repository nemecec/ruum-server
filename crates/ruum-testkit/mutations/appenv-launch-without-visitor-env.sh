# The launch answer leaves out the visitor check's settings (card APP-ENV): every app with the SDK on
# Kubernetes refuses to start its check, as before the card.
DESCRIPTION="a pod's app is not told which visitor tokens it accepts"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/visitor_env: self\.visitor_env\(&rec\.identity\)/visitor_env: Vec::new()/'
TESTS="-p ruum-runtime --test kube a_launch_names_the_visitor_tokens_the_run_accepts"
PLACEHOLDER=0
