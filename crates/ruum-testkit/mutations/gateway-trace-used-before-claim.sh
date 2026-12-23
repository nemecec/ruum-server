# A report uses a trace before the shared visit map answered (card CONSENT-1, Kimi's independent
# review, finding 1). Security rule: without an answer a trace has no page.
DESCRIPTION="a report uses a trace without a claim"
FILE="crates/ruum-gateway/src/session.rs"
PERL='s/owner\.is_some_and\(\|o\| o\.claim == Claim::Held\)/owner.is_some()/'
TESTS="-p ruum-gateway --lib session::tests"
PLACEHOLDER=0
