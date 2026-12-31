# Sessions, logins and partner keys ask only for the trash (card PROVSAFE).
DESCRIPTION="an app that the platform stopped takes sessions"
FILE="crates/ruum-core/src/apps/run_gate.rs"
PERL='s/matches!\(verdict, Ok\(\(\)\) \| Err\(Refusal::OverLimit\)\)/!matches!(verdict, Err(Refusal::Trashed))/'
TESTS="-p ruum-api --lib internal::tests::upstream_route::the_questions_of_the_gateway_follow_the_state_of_an_app -- --exact"
PLACEHOLDER=0
