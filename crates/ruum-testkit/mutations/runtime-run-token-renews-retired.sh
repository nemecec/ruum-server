# The server's run token source mints for a deployment that no longer serves (card RT-TOKEN).
# Security rule: the renewal is bounded to a live run of a live deployment; a run of a retired,
# expired or failed deployment gets no new workload token and its old one runs out.
DESCRIPTION="the run token source ignores whether the deployment serves"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/(record_env_of\(identity\.environment\))\n\s+&& serving\(&app, &dep, crate::now\(\)\)/$1/'
TESTS="-p ruum-core --lib run_tokens_only_for_a_deployment_that_serves"
PLACEHOLDER=0
