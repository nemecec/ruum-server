# The Kubernetes driver reports no run that goes on (card I-8; Kimi review 2 of I-8, finding 3).
DESCRIPTION="the Kubernetes driver counts a run only when it ends"
FILE="crates/ruum-runtime/src/kube/mod.rs"
PERL='s/self\.record_running\(&rec\);/let _ = Self::record_running;/'
TESTS="-p ruum-runtime --test kube another_server_process_adopts_the_instances -- --exact"
PLACEHOLDER=0
