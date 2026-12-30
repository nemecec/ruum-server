# Rule: an attempt at a link password counts before its verify, so attempts at the same time
# stay within the limit of the link.
DESCRIPTION="attempts at a link password are not counted before the verify"
FILE="crates/ruum-core/src/sharing/rules.rs"
PERL='s/        failures\.add\(&link, std::time::Instant::now\(\)\);\n//; s/if right \{\n(\s+)link_password_failures\(\)\.take_back\(&link\);/if !right {\n${1}link_password_failures().add(\&link, std::time::Instant::now());/'
TESTS="-p ruum-core --lib sharing::rules::tests::wrong_link_passwords_at_once_stay_within_the_limit -- --exact"
PLACEHOLDER=0
