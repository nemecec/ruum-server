# A tunnel stays open after the time of the stop, so its last bytes are counted by nobody (card SERVSAFE).
DESCRIPTION="a tunnel is not closed when the proxy stops"
FILE="crates/ruum-egress/src/proxy.rs"
PERL='s/\(\) = cut => \{\}/() = async { cut.await; std::future::pending::<()>().await } => {}/'
TESTS="-p ruum-egress --lib an_open_tunnel_is_closed_at_the_limit_of_the_stop"
PLACEHOLDER=0
