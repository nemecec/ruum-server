# A held call's question to the core runs past the call's deadline (card INT-COLD; Kimi review
# of INT-COLD, finding 1). Rule: every wait of a held call ends at the call's deadline.
DESCRIPTION="internal gateway waits for the core past a held call's deadline"
FILE="crates/ruum-runtime-api/src/internal.rs"
PERL='s/tokio::time::timeout_at\(started \+ deadline, question\)/tokio::time::timeout(Duration::from_secs(3600), question)/'
TESTS="-p ruum-runtime-api --test t6_world cold::a_core_question_in_flight_ends_at_the_deadline -- --exact"
PLACEHOLDER=0
