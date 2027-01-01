# A run of a job that was claimed before the stop signal is started after it (card SERVSAFE).
DESCRIPTION="a claimed run is started after the stop signal"
FILE="crates/ruum-runtime-api/src/scheduler.rs"
PERL='s/if self\.stop\.is_stopped\(\) \{(\s*\/\/ The signal came after the claim)/if self.settings.runs == 0 {$1/'
TESTS="-p ruum-runtime-api --test t6_world a_claimed_run_is_not_started_after_the_stop"
PLACEHOLDER=0
