# The scheduler goes on claiming jobs after the stop signal (card SERVSAFE).
DESCRIPTION="a scheduler that stops claims jobs"
FILE="crates/ruum-runtime-api/src/scheduler.rs"
PERL='s/while !self\.stop\.is_stopped\(\) \{/while self.settings.runs > 0 {/'
TESTS="-p ruum-runtime-api --test t6_world a_scheduler_that_stops_claims_nothing_and_lets_its_run_end"
PLACEHOLDER=0
