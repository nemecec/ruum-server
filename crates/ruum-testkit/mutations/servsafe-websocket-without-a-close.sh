# A gateway that stops drops its WebSockets without the close code for a restart (card SERVSAFE).
DESCRIPTION="a gateway that stops does not close its WebSockets"
FILE="crates/ruum-gateway/src/proxy.rs"
PERL='s/\(\) = &mut stopping => break \(Some\(CLOSE_RESTART\), false\),/() = \&mut stopping, if false => break (Some(CLOSE_RESTART), false),/'
TESTS="-p ruum-gateway --test long_answers_and_close_codes a_gateway_that_stops_lets_answers_end_and_writes_its_counts"
PLACEHOLDER=0
