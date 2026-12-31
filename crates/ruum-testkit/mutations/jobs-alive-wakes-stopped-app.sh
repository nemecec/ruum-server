# The sign of life of a job starts the sandbox of an app again that was put in the trash after the
# start of the run (backlog T-471). Two places ask the run gate before that start: the sign of life
# itself and the directory of the sandboxes. Without one of them the other still refuses, so the
# mutation breaks the gate that both ask.
DESCRIPTION="a running job wakes an app that is in the trash"
FILE="crates/ruum-core/src/apps/run_gate.rs"
PERL='s/if standing\.trashed \{/if false \&\& standing.trashed {/'
TESTS="-p ruum-runtime-api --test t6_world jobs::a_run_keeps_no_sandbox_of_a_stopped_app -- --exact"
PLACEHOLDER=0
