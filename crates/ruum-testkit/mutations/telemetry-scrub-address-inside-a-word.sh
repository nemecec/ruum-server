# An address without a digit inside a longer word stays in a server log (card TELE-KEEP, T-180).
# Privacy rule: IP addresses in server logs are replaced.
DESCRIPTION="a letters-only address that a letter touches stays in the log"
FILE="crates/ruum-core/src/telemetry/scrub.rs"
PERL='s/return !touched \|\| has_digit \|\| !ends_a_word\(first\);/return !touched || has_digit;/'
TESTS="-p ruum-core --lib telemetry::tests::addresses_go_and_code_paths_stay -- --exact"
PLACEHOLDER=0
