DESCRIPTION="an IPv6 network has no share of the bodies that the gateway reads"
FILE="crates/ruum-gateway/src/own_bodies.rs"
PERL='s/Some\(IpAddr::V6\(_\)\) => address::Prefix::Network/Some(IpAddr::V6(_)) => address::Prefix::Host/'
TESTS="-p ruum-gateway --lib own_bodies::tests::an_ipv6_network_has_a_share_of_every_kind"
