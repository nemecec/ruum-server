# The server's run token source mints for a live deployment without a row with no open record of
# a release start (card PREV-START; card RT-SEC, backlog T-307). Security rule: only the start
# before a release in progress (its record, opened by the release and ended with the start) gets
# run tokens before the release writes the row; the age of the deployment's ID is no proof.
DESCRIPTION="the start before a release gets run tokens without an open release record"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/\n\s+&& self\n\s+\.store\n\s+\.release_start_open\(identity\.tenant, identity\.app, identity\.deployment, now\)\n\s+\.await\?\)/)/'
TESTS="-p ruum-core --lib run_tokens_only_for_a_deployment_that_serves"
PLACEHOLDER=0
