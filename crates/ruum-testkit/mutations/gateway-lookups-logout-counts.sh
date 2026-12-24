# The sign-out of a good session counts as a value that is not valid (card GATEWAY-LOAD, independent
# Kimi review, finding 3). Rule: many people behind one address may sign out.
DESCRIPTION="a sign-out counts toward the limit of its source"
FILE="crates/ruum-gateway/src/session.rs"
PERL='s/Ok\(Some\(_\)\) => lookup\.ended\(\),/Ok(Some(_)) => lookup.answered(Some(false)),/'
TESTS="-p ruum-gateway --test gateway_load"
PLACEHOLDER=0
