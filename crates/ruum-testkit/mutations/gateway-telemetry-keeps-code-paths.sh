# The gateway keeps what it could take for a code path, `Abc::face` (card TELE-KEEP, T-176).
# Security rule: a short secret next to it is then no word of its own, and the core finds it no more.
DESCRIPTION="the gateway keeps code paths that are written like addresses"
FILE="crates/ruum-gateway/src/telemetry.rs"
PERL='s/&& Ipv6Addr::from_str\(cand\)\.is_ok\(\)/\&\& cand.bytes().any(|b| b.is_ascii_digit()) \&\& Ipv6Addr::from_str(cand).is_ok()/'
TESTS="-p ruum-gateway --lib telemetry::tests::a_short_secret_next_to_a_code_path_is_found -- --exact"
PLACEHOLDER=0
