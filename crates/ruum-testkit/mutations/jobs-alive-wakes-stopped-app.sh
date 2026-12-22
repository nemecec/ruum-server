# The sign of life of a job does not look whether the app still serves (backlog T-471): it starts
# the sandbox of an app again that was suspended or put in the trash after the start of the run.
DESCRIPTION="a running job wakes an app that is suspended or in the trash"
FILE="crates/ruum-core/src/apps/jobs/mod.rs"
PERL='s/&& self\.runtime\.serving\(&caller\)\.await\?\.is_some\(\)//'
TESTS="-p ruum-runtime-api --test t6_world jobs::a_run_keeps_no_sandbox_of_a_stopped_app -- --exact"
PLACEHOLDER=0
