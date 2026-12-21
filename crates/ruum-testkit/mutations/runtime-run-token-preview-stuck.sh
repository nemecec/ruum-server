# The server's run token source mints for a preview stuck in `running` whatever its stage `start`
# says (card RT-SEC, backlog T-308). Security rule: a preview whose stages run gets run tokens
# only while its stage `start` runs and for at most PREVIEW_START_LIMIT after that stage began,
# so a preview whose pipeline stopped does not renew tokens until it expires.
DESCRIPTION="a preview stuck in running gets run tokens whatever its stage start says"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/\n\s+&& start_runs\(&dep\.stages, now\)\)/)/'
TESTS="-p ruum-core --lib run_tokens_only_for_a_deployment_that_serves"
PLACEHOLDER=0
