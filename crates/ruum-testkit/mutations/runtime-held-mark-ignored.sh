# Every question of a held call counts against the caller's rate (card LIMITS-3, backlog
# T-312). Rule: a held call's questions to the core count once, at the first check, so held
# calls during a long wake do not use up the caller's rate for its other calls.
DESCRIPTION="the core ignores the held-call mark"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/\.and_then\(\|mark\| marks\.take\(&bound, mark, crate::now\(\)\)\);/.and_then(|_| None::<crate::apps::call_rates::held::Taken>);/'
TESTS="-p ruum-runtime-api --test t6_world cold::held_calls_do_not_use_up_the_callers_rate -- --exact"
PLACEHOLDER=0
