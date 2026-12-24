# Valid values count toward the limit of their source (card GATEWAY-LOAD). Rule: the visitors of an
# office behind one address are never refused because there are many of them.
DESCRIPTION="a valid value counts toward the limit of its source"
FILE="crates/ruum-gateway/src/lookup_limits.rs"
PERL='s/Some\(true\) => self\.limits\.is_valid\(&self\.value\),/Some(true) => self.count(Some(0)),/'
TESTS="-p ruum-gateway --lib lookup_limits::"
PLACEHOLDER=0
