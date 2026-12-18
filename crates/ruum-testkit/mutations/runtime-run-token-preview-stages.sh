# The server's run token source mints for a preview in any state, not only while its stages run
# (card PREV-START). Security rule: a new preview gets run tokens while the pipeline launches it
# (state `running`) and once it is ready; a failed, superseded or expired preview gets none.
DESCRIPTION="the run token source mints for a preview whose stages ended without a ready state"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/(dep\.environment == RecordEnv::Preview)\n\s+&& dep\.state == DeploymentState::Running/$1/'
TESTS="-p ruum-core --lib run_tokens_only_for_a_deployment_that_serves"
PLACEHOLDER=0
