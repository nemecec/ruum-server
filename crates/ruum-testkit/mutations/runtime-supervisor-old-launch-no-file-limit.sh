# The supervisor sets its own file size limit when the launch data of an older server names none
# (card SBX-2, finding S-1, Kimi round 1). Security rule: app code cannot fill the node's disk
# through /dev/termination-log, also during a rolling update.
DESCRIPTION="launch data without a file size limit starts the app without one"
FILE="crates/ruum-runtime/supervisor/src/run.rs"
PERL='s/\.get_or_insert\(DEFAULT_FILE_SIZE_LIMIT\);/.as_ref();/'
TESTS="-p ruum-supervisor --lib the_http_launch_writes_the_token_and_refuses_a_403"
PLACEHOLDER=0
