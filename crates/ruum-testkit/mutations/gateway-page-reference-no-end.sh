# The reference to a page holds for ever (card CONSENT-1). Security rule: it holds for minutes.
DESCRIPTION="a page reference never ends"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/let holds = end\.parse::<i64>\(\)\.ok\(\)\? >= now && /let holds = end.parse::<i64>().is_ok() \&\& /'
TESTS="-p ruum-gateway --lib reports::tests"
PLACEHOLDER=0
