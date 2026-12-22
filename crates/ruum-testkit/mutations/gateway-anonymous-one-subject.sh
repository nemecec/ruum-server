# Every visitor without an account gets the same ID (card CONSENT-1). Security rule: an app that
# keeps something per `sub` never shows one visitor what another one left.
DESCRIPTION="anonymous visitors share one subject"
FILE="crates/ruum-gateway/src/session.rs"
PERL='s/format!\("anonymous:\{\}", &random_value\(\)\[\.\.22\]\)/format!("anonymous:{}", "v".repeat(22))/'
TESTS="-p ruum-gateway --test no_cookie"
PLACEHOLDER=0
