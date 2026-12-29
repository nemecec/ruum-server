# The recheck counts from the moment when the app is reached, not from the check of the request (card
# LR-3). Security rule: a removed right ends within 5 s, also when the app had to wake first.
DESCRIPTION="the time that an app takes to wake does not count for the recheck"
FILE="crates/ruum-gateway/src/lib.rs"
PERL='s/allowed_at: arrived,/allowed_at: arrived + std::time::Duration::from_secs(2),/'
TESTS="-p ruum-gateway --test long_answers_and_close_codes a_right_that_ends_while_the_app_wakes_gets_nothing_of_it -- --exact"
PLACEHOLDER=0
