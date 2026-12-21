# The server's run token source mints for a preview whose stages run but that has no expiry time
# (card RT-SEC, backlog T-308). Security rule: only a preview with an expiry time that has not
# passed gets run tokens while its stages run; a hand-made or legacy row without one gets none.
DESCRIPTION="a running preview without an expiry time gets run tokens"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/(dep\.state == DeploymentState::Running\n\s+&& dep\.expires_at\.)is_some_and/${1}is_none_or/'
TESTS="-p ruum-core --lib run_tokens_only_for_a_deployment_that_serves"
PLACEHOLDER=0
