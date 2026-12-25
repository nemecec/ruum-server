# The gateway keeps what it could take for a code path, `Abc::face` (card TELE-KEEP, T-176).
# Security rule: the gateway goes on cutting what it cut before the card, letters-only addresses too.
DESCRIPTION="the gateway keeps code paths that are written like addresses"
FILE="crates/ruum-gateway/src/telemetry.rs"
PERL='s/&& Ipv6Addr::from_str\(cand\)\.is_ok\(\)/\&\& cand.bytes().any(|b| b.is_ascii_digit()) \&\& Ipv6Addr::from_str(cand).is_ok()/'
TESTS="-p ruum-gateway --lib telemetry::tests::the_gateway_still_cuts_what_is_written_like_an_address -- --exact"
PLACEHOLDER=0
