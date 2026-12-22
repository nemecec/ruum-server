# The current month ends an hour from now (card I-8; independent Kimi review, I8-04): in its last
# hour it holds use of the next month.
DESCRIPTION="the use of the next month counts in this one"
FILE="crates/ruum-core/src/usage/service.rs"
PERL='s/    hour_of\(now\) \+ time::Duration::hours\(1\)\n/    now + time::Duration::hours(1)\n/'
TESTS="-p ruum-core --lib usage::service_tests::in_memory::a_later_hour_is_not_in_the_month -- --exact"
PLACEHOLDER=0
