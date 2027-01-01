# A tunnel does not end by itself at the limit of the stop: it is dropped a moment later, without
# its log line (card SERVSAFE).
DESCRIPTION="a tunnel that the stop cuts has no log line"
FILE="crates/ruum-egress/src/proxy.rs"
PERL='s/\(\) = cut => \{\}/() = async { cut.await; std::future::pending::<()>().await } => {}/'
TESTS="-p ruum-egress --lib an_open_tunnel_is_closed_at_the_limit_of_the_stop"
PLACEHOLDER=0
